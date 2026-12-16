<script lang="ts">
  import { onMount } from 'svelte';
  import { api, sessionEpoch } from '../../lib/api/client';
  import type { Backup, Settings, SystemStatus } from '../../lib/api/types';
  import { errorDetail, errorText } from '../../lib/errors';
  import { bytes, dateTime } from '../../lib/format';
  import { i18n, tr, type LangPref } from '../../lib/i18n.svelte';
  import { known } from '../../lib/model/drafts.ts';
  import { createLoad } from '../../lib/model/load.ts';
  import { settingsForm, settingsPatch, type SettingsForm } from '../../lib/model/settings.ts';
  import type { Opt } from '../../lib/options';
  import { data } from '../../lib/stores/data.svelte';
  import { drafts } from '../../lib/stores/drafts.svelte';
  import { Task } from '../../lib/task.svelte';
  import { applyTheme, theme, type Theme } from '../../lib/theme.svelte';
  import { announce, toast } from '../../lib/ui.svelte';
  import { Validator } from '../../lib/validate.svelte';
  import Dropdown from '../../ui/Dropdown.svelte';
  import Failure from '../../ui/Failure.svelte';
  import Group from '../../ui/Group.svelte';
  import Icon from '../../ui/Icon.svelte';
  import Notice from '../../ui/Notice.svelte';
  import NumInput from '../../ui/NumInput.svelte';
  import PageHead from '../../ui/PageHead.svelte';
  import Rich from '../../ui/Rich.svelte';
  import Savebar from '../../ui/Savebar.svelte';
  import Seg from '../../ui/Seg.svelte';
  import Srow from '../../ui/Srow.svelte';
  import SwitchRow from '../../ui/SwitchRow.svelte';
  import ValueRow from '../../ui/ValueRow.svelte';

  // the form keeps the interval in minutes and the proxy as a dropdown value
  const v = new Validator();
  let root = $state<HTMLElement>();
  let saveText = $state<HTMLElement>();
  // what the server has, as a form; `s` is the form on screen
  const base = $derived(settingsForm(data.settings!));
  // Changes that were left unsaved are on screen again. A default proxy that was picked and then deleted on the
  // proxies page goes back to the saved one: it is not among the choices any more, and a save would be refused.
  function arriving(): SettingsForm {
    const saved = settingsForm(data.settings!);
    // a copy: the form on screen is edited, never what waits
    const kept = drafts.get('general');
    if (kept?.proxy && !known([Number(kept.proxy)], data.proxies).length) kept.proxy = saved.proxy;
    return kept ?? saved;
  }
  let s = $state(arriving());
  const sys = $state(createLoad(() => api<SystemStatus>('GET', '/system/status')));
  const status = $derived(sys.state.is === 'ready' ? sys.state.value : null);
  const saving = new Task();
  const backingUp = new Task();
  let backedUp = $state<Backup | null>(null);
  const REPO = 'https://github.com/DejavuMoe/NanoRSS';
  const dirty = $derived(JSON.stringify(s) !== JSON.stringify(base));
  // unsaved changes wait for this section while others are used, and the navigation says so
  $effect(() => drafts.keep('general', dirty ? s : null));
  const proxyOpts = $derived<Opt[]>([['', tr('直连')], ...data.proxies.map((p): Opt => [String(p.id), p.name])]);
  const WARN = {
    kek_in_data_dir: '加密主密钥与数据库存放在同一目录，建议通过 NANORSS_KEK 或单独挂载的文件提供。',
    no_https: '未检测到 HTTPS，登录 Cookie 无法使用 Secure 标志。',
  };

  onMount(() => sys.load());

  function save(): void {
    if (!v.check(root)) return;
    const epoch = sessionEpoch;
    void saving.run(async () => {
      try {
        const rerouted = s.proxy !== base.proxy || s.user_agent.trim() !== base.user_agent;
        const saved = await api<Settings>('PATCH', '/settings', settingsPatch(s));
        if (epoch !== sessionEpoch) return;
        data.settings = saved;
        // a new default network or User-Agent makes the server retry the feeds that were failing
        if (rerouted) data.watchFetches();
        s = settingsForm(data.settings);
        saveText?.focus();
      } catch (e) {
        if (epoch === sessionEpoch) toast(errorText(e));
      }
    });
  }
  const backup = (): Promise<unknown> =>
    backingUp.run(async () => {
      const epoch = sessionEpoch;
      try {
        const done = await api<Backup>('POST', '/system/backup');
        if (epoch !== sessionEpoch) return;
        backedUp = done;
        announce(tr('已备份'));
      } catch (e) {
        if (epoch === sessionEpoch) toast(errorText(e));
      }
    });
</script>

<PageHead title={tr('通用')} />
<!-- The page waits for the system status: its warnings are the first thing under the title, and must not push
     the page down when they arrive. -->
{#if sys.state.is === 'loading'}
  <p class="sr" role="status">{tr('加载中…')}</p>
  <div class="group__card" aria-hidden="true">
    {#each [0, 1, 2, 3] as i (i)}<div class="srow"><span class="skeleton skeleton--label"></span><span class="skeleton skeleton--control"></span></div>{/each}
  </div>
{:else}
{#each status?.warnings ?? [] as w (w)}<Notice kind="warn" body={tr(WARN[w])} />{/each}
<Group title={tr('界面')}>
  <Srow label={tr('主题')}>
    <Seg
      name="theme"
      label={tr('主题')}
      items={[
        ['light', tr('浅色')],
        ['dark', tr('深色')],
        ['system', tr('跟随系统')],
      ]}
      bind:value={theme.current}
      onchange={(t) => applyTheme(t as Theme)}
    />
  </Srow>
  <!-- option labels name each language in that language; it applies at once, like the theme -->
  <Srow id="g-lang" label={tr('语言')} hint={tr('只影响这个浏览器')}>
    <Dropdown
      id="g-lang"
      options={[
        ['auto', tr('跟随浏览器')],
        ['zh-CN', '简体中文', 'zh-CN'],
        ['en', 'English', 'en'],
      ]}
      value={i18n.pref}
      onchange={(l) =>
        i18n.set(l as LangPref).then(() => {
          // the catalog could not be read: nothing changed, and the choice shows what is still in use
          if (i18n.pref === l) announce(tr('界面语言已切换'));
          else toast(tr('无法加载英文界面，请稍后再试'));
        })}
    />
  </Srow>
</Group>
<div class="settings__set" bind:this={root} use:v.attach>
  <Group title={tr('阅读')}>
    <SwitchRow label={tr('打开文章时标为已读')} bind:checked={s.mark_read_on_open} />
    <SwitchRow label={tr('键盘快捷键')} bind:checked={s.keyboard_shortcuts}>
      {#snippet hint()}<Rich text={tr('按 {key} 查看全部快捷键')}><kbd>?</kbd></Rich>{/snippet}
    </SwitchRow>
    <Srow id="g-page" label={tr('每页文章数')} error={v.errors['g-page']}>
      <NumInput id="g-page" unit={tr('篇')} min="10" max="100" required bind:value={s.page_size} />
    </Srow>
  </Group>
  <Group title={tr('抓取')}>
    <Srow id="g-interval" label={tr('默认抓取间隔')} hint={tr('实际间隔会按订阅更新频率自适应')} error={v.errors['g-interval']}>
      <NumInput id="g-interval" unit={tr('分钟')} min="1" max="1440" required bind:value={s.default_interval} />
    </Srow>
    <Srow id="g-proxy" label={tr('默认网络')} hint={tr('订阅的网络为「跟随默认设置」时使用')}>
      <Dropdown id="g-proxy" options={proxyOpts} bind:value={s.proxy} />
    </Srow>
    <!-- a long value: the control takes a line of its own under the label -->
    <!-- what an empty box sends is said in the hint, not drawn in the box as if it were typed -->
    <Srow id="g-ua" label="User-Agent" error={v.errors['g-ua']} cls="srow--wide">
      {#snippet hint()}
        <Rich text={tr('抓取时向站点表明身份，订阅可以单独设置。留空则使用 {ua}')}><code>{data.settings!.default_user_agent}</code></Rich>
      {/snippet}
      <input
        class="input input--mono"
        id="g-ua"
        maxlength="512"
        pattern="[ -~]*"
        data-pattern-msg={tr('只能使用英文字母、数字和常见符号')}
        autocorrect="off"
        autocapitalize="none"
        spellcheck="false"
        bind:value={s.user_agent}
      />
    </Srow>
    <SwitchRow
      label={tr('获取网站图标')}
      hint={tr('按每个订阅的网络设置（含代理）获取并保存在服务器上，浏览器不会访问来源网站')}
      bind:checked={s.fetch_favicons}
    />
  </Group>
  <Group title={tr('数据保留')} note={tr('星标文章永不清理')}>
    <Srow id="g-read" label={tr('已读文章保留')} error={v.errors['g-read']}>
      <NumInput id="g-read" unit={tr('天')} min="1" max="3650" required bind:value={s.retain_read_days} />
    </Srow>
    <Srow id="g-unread" label={tr('未读文章保留')} error={v.errors['g-unread']}>
      <NumInput id="g-unread" unit={tr('天')} min="1" max="3650" required bind:value={s.retain_unread_days} />
    </Srow>
  </Group>
</div>
<Savebar
  {dirty}
  busy={saving.busy}
  ondiscard={() => {
    s = settingsForm(data.settings!);
    v.reset();
    saveText?.focus();
  }}
  onsave={save}
  bind:text={saveText}
/>
<Group title={tr('系统')}>
    {#if status}
      <ValueRow label={tr('版本')}>
        <a class="link" href="{REPO}/releases/tag/v{status.version}" target="_blank" rel="noopener noreferrer">{status.version}<Icon id="external" /></a>
      </ValueRow>
      <ValueRow label={tr('启动于')} value={dateTime(status.started_at)} />
      <ValueRow label={tr('数据库')} value={bytes(status.db_size_bytes)} />
      <ValueRow label={tr('正在抓取')} value={tr('{n} 个订阅', { n: status.fetching })} />
    {:else if sys.state.is === 'failed'}
      <!-- the status could not be read: say so in its place. Backing up does not depend on it and stays. -->
      <div class="srow"><Failure title={tr('无法读取系统状态')} body={errorText(sys.state.error)} detail={errorDetail(sys.state.error)} retry={() => sys.load()} /></div>
    {/if}
    <Srow label={tr('备份数据库')}>
      {#snippet hint()}
        {#if backedUp}
          <!-- the result stays where the action is: which file, how large -->
          <Rich text={tr('已备份到 {path}（{size}）', { size: bytes(backedUp.size_bytes) })}><code>{backedUp.file}</code></Rich>
        {:else}
          <Rich text={tr('写入数据目录下的 {path}')}><code>backups/</code></Rich>
        {/if}
      {/snippet}
      <button type="button" class="btn" aria-busy={backingUp.busy || undefined} onclick={backup}
        ><Icon id="database" /><span class="btn__label">{tr('立即备份')}</span></button
      >
    </Srow>
  </Group>
{/if}
