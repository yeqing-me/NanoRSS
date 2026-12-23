<script lang="ts">
  /*
   * Wide screens: side nav + page. Phones: a two-level stack. /settings is the index (the nav drawn as a
   * grouped list with chevrons); a section replaces it and carries a back button. The level that is not
   * current is hidden, so it can't take focus. Moving between levels slides (router view transition).
   */
  import { tick, untrack, type Component } from 'svelte';
  import { errorDetail, errorText } from '../lib/errors';
  import { tr } from '../lib/i18n.svelte';
  import { router } from '../lib/router.svelte';
  import { data, type Part } from '../lib/stores/data.svelte';
  import { drafts } from '../lib/stores/drafts.svelte';
  import { shell } from '../lib/stores/shell.svelte';
  import { arm, media, MOD } from '../lib/ui.svelte';
  import Credit from '../ui/Credit.svelte';
  import Failure from '../ui/Failure.svelte';
  import Icon from '../ui/Icon.svelte';
  import IconButton from '../ui/IconButton.svelte';
  import Account from './settings/Account.svelte';
  import Feeds from './settings/Feeds.svelte';
  import Filtered from './settings/Filtered.svelte';
  import Folders from './settings/Folders.svelte';
  import General from './settings/General.svelte';
  import Github from './settings/Github.svelte';
  import Opml from './settings/Opml.svelte';
  import Privacy from './settings/Privacy.svelte';
  import Proxies from './settings/Proxies.svelte';
  import Public from './settings/Public.svelte';

  // `needs`: the shared data the section cannot work without. When one of them could not be read, the section
  // says so in its place, with Retry; the other sections and the reader are not affected.
  type Sec = [id: string, label: string, icon: string, page: Component, needs: Part[]];
  const SECTIONS: [string, Sec[]][] = [
    [
      '内容',
      [
        ['feeds', '订阅', 'rss', Feeds, ['feeds', 'folders']],
        ['folders', '文件夹', 'folder', Folders, ['folders', 'feeds']],
        ['github', 'GitHub', 'branch', Github, ['feeds']],
        ['opml', 'OPML', 'file-up', Opml, []],
        ['filtered', '已过滤', 'eye-off', Filtered, ['feeds']],
      ],
    ],
    ['分享', [['public', '公开页面', 'share', Public, ['feeds', 'folders']]]],
    [
      '系统',
      [
        ['proxies', '代理', 'globe', Proxies, ['proxies']],
        ['privacy', '隐私', 'eye-off', Privacy, ['settings']],
        ['general', '通用', 'settings', General, ['settings', 'proxies']],
        ['account', '账户', 'user', Account, []],
      ],
    ],
  ];
  const ALL = SECTIONS.flatMap((g) => g[1]);

  const phone = $derived(media('(width < 48em)').current);
  const slug = $derived(router.path.split('/')[2] ?? '');
  const found = $derived(ALL.find((s) => s[0] === slug));
  // /settings opens the first section on a wide screen; on a phone it is the index of the stack.
  const section = $derived(found ?? (phone || slug ? undefined : ALL[0]));

  $effect(() => {
    if (slug && !found) untrack(() => router.navigate('/settings', { replace: true }));
  });
  $effect(() => {
    document.title = `${section ? `${tr(section[1])} · ` : ''}${tr('设置')} · NanoRSS`;
  });

  // A new section starts at the top. Before rendering, so a page that scrolls to something of its own on arrival
  // (?edit= on the feeds page) is not undone.
  $effect.pre(() => {
    void router.path;
    window.scrollTo(0, 0);
    untrack(() => arm.clear());
  });
  // Where focus lands after a move between levels: the new view's heading going in, the row we came from going back.
  $effect(() => {
    const to = router.path;
    untrack(() => {
      const from = router.from;
      // Only a move between levels moves focus. On arrival (a reload, a link from outside) nothing was left
      // behind, and a heading that takes focus by itself is drawn with a focus ring nobody asked for.
      if (!phone || !from) return;
      const sel =
        to.startsWith('/settings/') && !from.startsWith('/settings/')
          ? '.settings__main h1'
          : to === '/settings' && from.startsWith('/settings/')
            ? `.settings__nav a[href="${from}"]`
            : to === '/settings'
              ? '.settings__title'
              : null;
      if (sel) void tick().then(() => document.querySelector<HTMLElement>(sel)?.focus({ preventScroll: true }));
    });
  });
</script>

<div class="settings" class:settings--stack={phone}>
  <nav class="settings__nav" aria-label={tr('设置分区')} hidden={phone && !!section}>
    <div class="settings__navhead">
      <a class="act settings__back" href="/unread"><Icon id="chevron-left" /><span class="btn__label">{tr('返回阅读')}</span></a>
      <IconButton icon="search" label={tr('搜索或跳转')} key="{MOD}+K" onclick={() => shell.open('command')} />
    </div>
    {#if phone}<h1 class="settings__title" tabindex="-1">{tr('设置')}</h1>{/if}
    {#each SECTIONS as [group, items] (group)}
      <div class="navgroup">
        <h2 class="navgroup__label">{tr(group)}</h2>
        <ul class="navlist">
          {#each items as [id, label, icon] (id)}
            <li>
              <a class="navitem" href="/settings/{id}" aria-current={section?.[0] === id && !phone ? 'page' : undefined}
                ><span class="navitem__slot"><Icon id={icon} cls="navitem__icon" /></span><span class="navitem__name">{tr(label)}</span
                ><!-- in words (a dot would need explaining, and has no tooltip on touch); the space is for the row's name -->{#if id in drafts.kept}{' '}<span
                    class="navitem__mark">{tr('未保存')}</span
                  >{/if}{#if phone}<Icon id="chevron-right" cls="navitem__chev" />{/if}</a
              >
            </li>
          {/each}
        </ul>
      </div>
    {/each}
    <Credit />
  </nav>
  {#if phone && section}
    <header class="settings__bar">
      <a class="act settings__up" href="/settings"><Icon id="chevron-left" /><span class="btn__label">{tr('设置')}</span></a>
    </header>
  {/if}
  <main class="settings__main" id="main" hidden={!section}>
    <div class="settings__inner">
      {#if section}
        {@const Page = section[3]}
        {@const failed = data.failure(section[4])}
        {#if failed != null}
          <header class="pagehead"><div class="pagehead__text"><h1 tabindex="-1">{tr(section[1])}</h1></div></header>
          <Failure
            title={tr('无法读取这个分区需要的数据')}
            body={errorText(failed)}
            detail={errorDetail(failed)}
            retry={() => data.loadAll(section[4])}
          />
        {:else}
          <Page />
        {/if}
      {/if}
    </div>
  </main>
</div>
