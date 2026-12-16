<script lang="ts">
  // Add a subscription: pick a driver type first, then enter its address below. A feed address is discovered
  // (then a candidate is picked); a GitHub repository is parsed as you type, with its sub-feeds. One <form>
  // per step; Enter submits.
  import { api, sessionEpoch } from '../lib/api/client';
  import { latest } from '../lib/model/async.ts';
  import { DRIVERS, githubRepo, type Driver } from '../lib/model/drivers.ts';
  import type { Candidate, Feed } from '../lib/api/types';
  import { errorText } from '../lib/errors';
  import { tr, trc } from '../lib/i18n.svelte';
  import { folderId, folderOptions, network, networkOptions, type Opt } from '../lib/options';
  import { router } from '../lib/router.svelte';
  import { data } from '../lib/stores/data.svelte';
  import { shell } from '../lib/stores/shell.svelte';
  import { announce, toast } from '../lib/ui.svelte';
  import { Validator } from '../lib/validate.svelte';
  import Dropdown from '../ui/Dropdown.svelte';
  import Field from '../ui/Field.svelte';
  import Icon from '../ui/Icon.svelte';
  import IconButton from '../ui/IconButton.svelte';
  import Modal from '../ui/Modal.svelte';
  import Rich from '../ui/Rich.svelte';
  import Seg from '../ui/Seg.svelte';

  const KINDS = [
    ['releases', 'Releases'],
    ['commits', 'Commits'],
    ['tags', 'Tags'],
  ] as const;

  const v = new Validator();
  let form = $state<HTMLFormElement>();
  /**
   * input: typing an address; discovering: looking for feeds at it; found: picking one of the feeds found (they
   * exist only there); subscribing: the subscription is on its way, from the screen it was asked on.
   */
  type Screen = { is: 'input' } | { is: 'found'; candidates: Candidate[]; chosen: string };
  type Stage = Screen | { is: 'discovering' } | { is: 'subscribing'; from: Screen };
  let stage = $state<Stage>({ is: 'input' });
  /** What is on screen: a discovery shows the address it looks at, a subscription the screen it was asked on. */
  const screen = $derived<Screen>(stage.is === 'subscribing' ? stage.from : stage.is === 'discovering' ? { is: 'input' } : stage);
  const busy = $derived(stage.is === 'discovering' || stage.is === 'subscribing');
  let value = $state('');
  let driver = $state<Driver>('feed');
  let nsMode = $state<'rss' | 'web'>('rss');
  let cookie = $state('');
  const driverOptions = (): Opt[] => DRIVERS.map(([id, label]): Opt => [id, label]);
  let netOpen = $state(false);
  let kinds = $state<string[]>(['releases']);
  let kindsMissing = $state(false);
  let folder = $state('');
  let net = $state('inherit');
  /** Only the discovery of the address as it is now may answer: typing meanwhile makes it stale. */
  const discovering = latest();

  // every open starts fresh
  $effect(() => {
    void shell.addSeq;
    discovering.cancel();
    stage = { is: 'input' };
    value = '';
    driver = 'feed';
    nsMode = 'rss';
    cookie = '';
    netOpen = false;
    kinds = ['releases'];
    kindsMissing = false;
    folder = '';
    net = 'inherit';
    v.reset();
  });

  const gh = $derived(driver === 'github' && screen.is === 'input' ? githubRepo(value.trim()) : null);
  const open = $derived(shell.dialog === 'add');

  /** The address changed: what was found for the old one, or is still being looked for, is about another address. */
  function typed(): void {
    if (stage.is === 'discovering' || stage.is === 'found') {
      discovering.cancel();
      stage = { is: 'input' };
    }
  }

  /** The driver changed: an answer for the old driver is about another kind of form. */
  function driverChanged(next: string): void {
    driver = next as Driver;
    nsMode = 'rss';
    cookie = '';
    discovering.cancel();
    stage = { is: 'input' };
    kindsMissing = false;
    v.reset();
  }

  function done(feeds: Feed[], name: string, mine: boolean): void {
    if (mine) shell.close();
    // the server reuses the id of the newest feed once it is gone: these are new, whatever went under their ids before
    data.addFeeds(feeds);
    void Promise.all([data.loadFeeds(), data.loadCounters()]);
    const first = feeds[0];
    toast(name, first ? { label: tr('查看'), run: () => router.navigate(`/feed/${first.id}`) } : undefined);
  }

  async function submit(ev: SubmitEvent): Promise<void> {
    ev.preventDefault();
    if (busy || !v.check(form)) return;
    if (driver === 'nodeseek') {
      delete v.errors['add-kind'];
      const from = screen;
      const epoch = sessionEpoch;
      const opened = shell.addSeq;
      const mine = (): boolean => epoch === sessionEpoch && opened === shell.addSeq && shell.dialog === 'add';
      stage = { is: 'subscribing', from };
      try {
        const body: Record<string, unknown> = { mode: nsMode, folder_id: folderId(folder), ...network(net) };
        if (nsMode === 'web' && cookie.trim()) body.cookie = cookie.trim();
        const feed = await api<Feed>('POST', '/nodeseek/feeds', body);
        if (epoch !== sessionEpoch) return;
        // the server fetches the first batch in the background; follow it so the row turns to its result
        data.watchFetches();
        done([feed], tr('已订阅 {name}', { name: feed.title }), mine());
      } catch (e) {
        if (!mine()) return;
        v.fail('add-kind', errorText(e));
      }
      if (mine()) stage = { is: 'input' };
      return;
    }
    // what is asked for, as it is now: the form may change while the answer is on its way
    if (driver === 'github' && !gh) {
      v.fail('add-url', tr('请输入 owner/repo 或 GitHub 仓库地址'));
      return;
    }
    const repo = gh;
    const picked = [...kinds];
    if (repo && !picked.length) {
      kindsMissing = true;
      announce(tr('请至少选择一个子源'), 400);
      return;
    }
    const from = screen;
    const discovery = !repo && from.is === 'input';
    // only the discovery of the address as it is now may answer: typing meanwhile cancels it (`typed`)
    const current = discovery ? discovering.begin() : () => true;
    const where = { folder_id: folderId(folder), ...network(net) };
    // An answer belongs to the dialog that asked. Once that one was closed (and maybe opened again, empty), a
    // subscription still counts, but nothing of the answer is put into the form.
    const epoch = sessionEpoch;
    const opened = shell.addSeq;
    const mine = (): boolean => epoch === sessionEpoch && opened === shell.addSeq && shell.dialog === 'add';
    // A discovery answers for the address, route and driver it was asked with: when any was edited it is dropped.
    const sent = { url: value.trim(), net, driver };
    const same = (): boolean => value.trim() === sent.url && net === sent.net && driver === sent.driver;
    try {
      if (repo) {
        stage = { is: 'subscribing', from };
        const feeds = await api<Feed[]>('POST', '/github/repos', { repo, sources: picked.map((kind) => ({ kind })), ...where });
        if (epoch !== sessionEpoch) return;
        // repositories are only queued by the server: follow their first fetch
        data.watchFetches();
        const names = KINDS.filter((k) => picked.includes(k[0])).map((k) => k[1]).join(', ');
        done(feeds, tr('已订阅 {repo} 的 {kinds}', { repo, kinds: names }), mine());
      } else if (discovery) {
        stage = { is: 'discovering' };
        const r = await api<{ candidates: Candidate[] }>('POST', '/feeds/discover', { url: sent.url, ...network(sent.net) });
        if (!mine() || !current()) return;
        stage = same() ? { is: 'found', candidates: r.candidates, chosen: r.candidates[0]?.url ?? '' } : { is: 'input' };
        return;
      } else if (from.is === 'found') {
        stage = { is: 'subscribing', from };
        const feed = await api<Feed>('POST', '/feeds', { url: from.chosen, ...where });
        if (epoch !== sessionEpoch) return;
        done([feed], tr('已订阅 {name}', { name: feed.title }), mine());
      }
      if (mine()) stage = { is: 'input' };
    } catch (e) {
      if (!mine() || !current()) return;
      stage = { is: 'input' };
      // a discovery that failed for an address or route that is no longer the form's says nothing about the one that is
      if (discovery && !same()) return;
      v.fail('add-url', errorText(e));
    }
  }
</script>

{#snippet place()}
  <div class="grid2">
    <Field id="add-folder" label={trc('field', '文件夹')}><Dropdown id="add-folder" options={folderOptions()} bind:value={folder} /></Field>
    <Field id="add-net" label={tr('网络')}><Dropdown id="add-net" options={networkOptions()} bind:value={net} /></Field>
  </div>
{/snippet}
{#snippet networkSettings()}
  <div class="disclose">
    <button type="button" class="disclose__toggle" aria-expanded={netOpen} aria-controls={netOpen ? 'add-net-panel' : undefined} onclick={() => (netOpen = !netOpen)}
      ><Icon id="chevron-right" /><span class="btn__label">{tr('网络设置')}</span></button
    >
    {#if netOpen}
      <div id="add-net-panel">
        <Field id="add-net" label={tr('网络')}><Dropdown id="add-net" options={networkOptions()} bind:value={net} /></Field>
      </div>
    {/if}
  </div>
{/snippet}
{#snippet primary(label: string)}
  <button class="btn btn--primary" aria-busy={busy || undefined} aria-disabled={busy || undefined}>{label}</button>
{/snippet}

<Modal
  {open}
  labelledby="add-title"
  dismissable={stage.is === 'input' && (driver === 'nodeseek' ? !cookie.trim() : !value.trim())}
  onclose={() => shell.close()}
  onopen={(d) => d.querySelector<HTMLElement>('#add-url')?.focus()}
>
  <form method="post" novalidate class="dialog__form" bind:this={form} use:v.attach onsubmit={submit}>
    <div class="dialog__head">
      <h1 id="add-title">{tr('添加订阅')}</h1>
      <IconButton icon="x" label={tr('关闭')} key="Esc" onclick={() => shell.close()} />
    </div>
    <div class="dialog__body">
      <Field id="add-kind" label={tr('类型')} error={v.errors['add-kind']}>
        <Dropdown id="add-kind" options={driverOptions()} value={driver} onchange={driverChanged} />
      </Field>
      {#if driver === 'nodeseek'}
        <div class="field">
          <span class="field__label">{tr('抓取方式')}</span>
          <Seg name="ns-mode" label={tr('抓取方式')} items={[['rss', 'RSS'], ['web', tr('网页抓取')]]} bind:value={nsMode} onchange={() => v.reset()} />
        </div>
        {#if nsMode === 'web'}
          <Field id="add-cookie" label={tr('Cookie（可选）')}>
            <input
              class="input input--mono"
              id="add-cookie"
              name="cookie"
              type="text"
              maxlength="8192"
              autocomplete="off"
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
              bind:value={cookie}
            />
          </Field>
        {/if}
        {@render networkSettings()}
      {:else}
      <Field id="add-url" label={driver === 'github' ? tr('GitHub 仓库') : tr('网址')} error={v.errors['add-url']}>
        {#snippet hint()}
          {driver === 'github' ? tr('owner/repo 或 GitHub 仓库地址') : tr('订阅地址或网站首页')}
        {/snippet}
        <input
          class="input"
          id="add-url"
          name="url"
          type="text"
          inputmode="url"
          enterkeyhint="go"
          autocomplete="off"
          autocorrect="off"
          autocapitalize="none"
          spellcheck="false"
          required
          bind:value
          oninput={typed}
        />
      </Field>
      {#if driver === 'github' && gh}
        <p class="detected">
          <Icon id="branch" /><span><Rich text={tr('GitHub 仓库 {repo}')}><strong>{gh}</strong></Rich></span>
        </p>
        <fieldset aria-describedby={kindsMissing ? 'add-kinds-error' : undefined}>
          <legend class="legend">{tr('子源')}</legend>
          <div class="checks-inline">
            {#each KINDS as [k, label] (k)}
              <label class="pill"
                ><input
                  type="checkbox"
                  name="kinds"
                  value={k}
                  checked={kinds.includes(k)}
                  onchange={(ev) => {
                    kinds = ev.currentTarget.checked ? [...kinds, k] : kinds.filter((x) => x !== k);
                    kindsMissing = false;
                  }}
                /><span
                  ><Icon id="check" cls="pill__on" /><Icon id="plus" cls="pill__off" />{label}</span
                ></label
              >
            {/each}
          </div>
          {#if kindsMissing}<p class="field__error" id="add-kinds-error"><Icon id="alert" /><span>{tr('请至少选择一个子源')}</span></p>{/if}
        </fieldset>
        {@render place()}
      {:else if screen.is === 'found' && screen.candidates.length === 1}
        {@const only = screen.candidates[0]!}
        <!-- one address found: nothing to choose, the card says what will be subscribed -->
        <div>
          <p class="legend">{tr('找到这个订阅')}</p>
          <div class="choices">
            <div class="choice choice--only">
              <Icon id="rss" /><span class="choice__text"><span>{only.title || only.url}</span><small>{only.url}</small></span>
            </div>
          </div>
        </div>
        {@render place()}
      {:else if screen.is === 'found'}
        {@const found = screen}
        <fieldset>
          <legend class="legend">{tr('找到 {n} 个订阅地址，选择一个', { n: found.candidates.length })}</legend>
          <div class="choices">
            {#each found.candidates as c (c.url)}
              <label class="choice"
                ><input type="radio" name="candidate" value={c.url} checked={found.chosen === c.url} onchange={() => (found.chosen = c.url)} /><span class="choice__text"
                  ><span>{c.title || c.url}</span><small>{c.url}</small></span
                ></label
              >
            {/each}
          </div>
        </fieldset>
        {@render place()}
      {:else}
        {@render networkSettings()}
      {/if}
      {/if}
    </div>
    <div class="dialog__foot">
      {#if screen.is === 'found'}
        <button type="button" class="btn" onclick={() => (stage = { is: 'input' })}>{tr('返回')}</button>{@render primary(trc('verb', '订阅'))}
      {:else}
        <button type="button" class="btn" onclick={() => shell.close()}>{tr('取消')}</button>{@render primary(
          driver === 'github' || driver === 'nodeseek' ? trc('verb', '订阅') : tr('查找订阅'),
        )}
      {/if}
    </div>
  </form>
</Modal>
