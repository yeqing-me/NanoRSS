<script lang="ts">
  // Subscriptions grouped by folder. A row says what the subscription is and whether it is healthy, then only the
  // settings that differ from the defaults; the address and the schedule are in the editor (FeedEditor). A group
  // folds and its checkbox picks everything in it. Picking any row brings up the bulk bar (BulkBar). Unsubscribing
  // leaves a receipt where the row was. What is listed, grouped and picked is decided in lib/model/feeds.ts.
  import { onDestroy, tick, untrack } from 'svelte';
  import { api, sessionEpoch } from '../../lib/api/client';
  import type { Feed } from '../../lib/api/types';
  import { errorText } from '../../lib/errors';
  import { hostname } from '../../lib/format';
  import { tr, trc } from '../../lib/i18n.svelte';
  import { groupKey, grouped, hidden, problemIds, resubscription, shown } from '../../lib/model/feeds.ts';
  import type { Opt } from '../../lib/options';
  import { router } from '../../lib/router.svelte';
  import { data } from '../../lib/stores/data.svelte';
  import { shell } from '../../lib/stores/shell.svelte';
  import { announce, arm, flash, flashes, toast } from '../../lib/ui.svelte';
  import { feedState, refreshFeed, STATUS_CLASS } from '../../reader/status';
  import { relative } from '../../lib/format';
  import Dropdown from '../../ui/Dropdown.svelte';
  import Icon from '../../ui/Icon.svelte';
  import IconButton from '../../ui/IconButton.svelte';
  import FeedIcon from '../../ui/FeedIcon.svelte';
  import PageHead from '../../ui/PageHead.svelte';
  import BulkBar from './BulkBar.svelte';
  import FeedEditor from './FeedEditor.svelte';

  let query = $state('');
  // null: every feed. A set: the problems tab, holding what had a problem when it was chosen (model/feeds.ts).
  let kept = $state<Set<number> | null>(null);
  const problemsOnly = $derived(kept != null);
  // 'all', 'none' (uncategorised) or a folder id
  let folder = $state('all');
  let editing = $state<number | null>(null);
  let busy = $state<Record<number, boolean>>({});
  let search = $state<HTMLInputElement>();
  let folded = $state<Record<string, boolean>>({});
  let sel = $state<Record<number, boolean>>({});

  const folderFilter = $derived<Opt[]>([
    ['all', tr('全部文件夹')],
    ...data.folders.map((f): Opt => [String(f.id), f.name]),
    ['none', tr('未分类')],
  ]);
  const list = $derived(shown(data.feeds, { query, folder, kept }));
  // a recovered feed keeps its row until the filters change; then the tab starts over from what is broken now
  $effect(() => {
    void [query, folder];
    untrack(() => {
      if (kept) kept = problemIds(data.feeds);
    });
  });
  // a group is listed while it has a feed or a receipt to show
  const groups = $derived(
    grouped(data.folders, list, tr('未分类'))
      .map((g) => ({ ...g, receipts: receipts.filter((r) => r.where === g.key) }))
      .filter((g) => g.feeds.length || g.receipts.length),
  );
  // Only what the filters show can be picked: a bulk action never reaches a row the user cannot see.
  const picked = $derived(list.filter((f) => sel[f.id]));
  $effect(() => {
    const now = list;
    untrack(() => {
      for (const id of hidden(sel, now)) delete sel[id];
    });
  });

  // one editor at a time; pressing Edit on the open row closes it
  function edit(f: Feed | null): void {
    arm.clear();
    editing = f && editing !== f.id ? f.id : null;
  }
  // ?status=problems, ?folder=<id> and ?edit=<id> are requests from elsewhere (the sidebar, the Folders page, a feed's
  // header, the palette). They apply when they arrive, also while this page is already open.
  $effect(() => {
    const q = new URLSearchParams(router.search);
    untrack(() => {
      kept = q.get('status') === 'problems' ? problemIds(data.feeds) : null;
      // a folder that does not exist (deleted, or a made-up address) filters nothing out: every feed is listed
      const asked = q.get('folder') ?? 'all';
      folder = asked === 'all' || asked === 'none' || data.folderById.has(Number(asked)) ? asked : 'all';
      const f = data.feedById.get(Number(q.get('edit')));
      if (!f || editing === f.id) return;
      // the row asked for is shown, even in a group that was folded
      folded[groupKey(f)] = false;
      edit(f);
      void tick().then(() => document.querySelector('.table__row.is-open')?.scrollIntoView({ block: 'center' }));
    });
  });
  const focusEdit = (id: number): Promise<void> => tick().then(() => document.querySelector<HTMLElement>(`[data-edit="${id}"]`)?.focus());

  async function refresh(f: Feed, resume = false): Promise<void> {
    if (busy[f.id]) return;
    busy[f.id] = true;
    await refreshFeed(f, resume);
    busy[f.id] = false;
  }
  async function refreshAll(): Promise<void> {
    const epoch = sessionEpoch;
    try {
      await api('POST', '/feeds/refresh');
      if (epoch !== sessionEpoch) return;
      data.watchFetches();
      flash('feeds', tr('已将全部订阅加入抓取队列'));
    } catch (e) {
      if (epoch === sessionEpoch) toast(errorText(e));
    }
  }

  /* ---------- receipts: what was unsubscribed, where its row was ---------- */

  interface Receipt {
    id: number;
    feeds: Feed[];
    /** Group key, or 'top' for a bulk action. */
    where: string;
  }
  let receipts = $state<Receipt[]>([]);
  let seq = 0;
  // the timers that take receipts away end with the page
  const timers = new Set<number>();
  onDestroy(() => {
    for (const t of timers) clearTimeout(t);
    timers.clear();
  });
  // no subscription at all (and no receipt of one just removed): the page is a starting point, not a filter
  const none = $derived(!data.feeds.length && !receipts.length);

  function receipt(feeds: Feed[], where: string): void {
    const r = { id: ++seq, feeds, where };
    receipts.push(r);
    // it leaves by itself, but not from under the pointer or the focus
    const wait = (ms: number): void => {
      const t = window.setTimeout(() => {
        timers.delete(t);
        const el = document.querySelector(`[data-receipt="${r.id}"]`);
        if (el && (el.matches(':hover') || el.contains(document.activeElement))) return wait(2000);
        receipts = receipts.filter((x) => x.id !== r.id);
      }, ms);
      timers.add(t);
    };
    wait(8000);
    void tick().then(() => document.querySelector<HTMLElement>(`[data-receipt="${r.id}"] button`)?.focus());
  }
  // Subscribes again with the same address and every setting the feed had, in one request each. The deleted
  // articles do not come back, hence not "undo". A GitHub repository is added again from the add dialog (its
  // sub-feeds are chosen there), so the receipt says which ones were left out.
  async function resubscribe(r: Receipt): Promise<void> {
    receipts = receipts.filter((x) => x.id !== r.id);
    let first: number | null = null;
    let done = 0;
    const epoch = sessionEpoch;
    const plain = r.feeds.filter((x) => !x.github && !x.nodeseek);
    const skipped = r.feeds.length - plain.length;
    for (const f of plain) {
      try {
        const n = await api<Feed>('POST', '/feeds', resubscription(f, data.folderById.has(f.folder_id ?? -1)));
        if (epoch !== sessionEpoch) return;
        // a new subscription may carry the id of the one just unsubscribed: it is not a late answer about that one
        data.addFeed(n);
        first ??= n.id;
        done++;
      } catch (e) {
        if (epoch !== sessionEpoch) return;
        toast(tr('无法重新订阅 {name}：{error}', { name: f.title, error: errorText(e) }));
      }
    }
    void data.loadCounters();
    if (skipped) toast(tr('已重新订阅 {n} 个订阅；{skipped} 个 GitHub 仓库或 NodeSeek 订阅需要在「添加订阅」中重新添加', { n: done, skipped }));
    if (first != null) {
      if (!skipped) announce(tr('已重新订阅'));
      void focusEdit(first);
    }
  }

  /* ---------- selection ---------- */

  function pickGroup(feeds: Feed[], on: boolean): void {
    for (const f of feeds) {
      if (on) sel[f.id] = true;
      else delete sel[f.id];
    }
  }
</script>

{#snippet receiptRows(where: string)}
  {#each receipts.filter((r) => r.where === where) as r (r.id)}
    <li class="table__row table__row--center table__receipt" data-receipt={r.id}>
      <Icon id="check" cls="table__receipt-icon" />
      <span class="table__receipt-text"
        >{r.feeds.length === 1
          ? tr('已退订「{name}」，文章已删除', { name: r.feeds[0]!.title })
          : tr('已退订 {n} 个订阅，文章已删除', { n: r.feeds.length })}</span
      >
      {#if r.feeds.some((f) => !f.github)}
        <button type="button" class="btn btn--sm" onclick={() => resubscribe(r)}>{tr('重新订阅')}</button>
      {/if}
      <IconButton
        icon="x"
        label={tr('关闭')}
        onclick={() => {
          receipts = receipts.filter((x) => x.id !== r.id);
          search?.focus();
        }}
      />
    </li>
  {/each}
{/snippet}

<PageHead title={tr('订阅')} desc={flashes.feeds ?? (none ? undefined : tr('{n} 个订阅 · {unread} 篇未读', { n: data.feeds.length, unread: data.unread }))}>
  {#snippet actions()}
    {#if !none}<button type="button" class="btn" onclick={refreshAll}><Icon id="refresh" /><span class="btn__label">{tr('全部刷新')}</span></button>{/if}
    <button type="button" class="btn btn--primary" onclick={() => shell.open('add')}
      ><Icon id="plus" /><span class="btn__label">{tr('添加订阅')}</span></button
    >
  {/snippet}
</PageHead>
{#if none}
  <div class="empty empty--inline">
    <Icon id="rss" cls="empty__icon" />
    <p class="empty__title">{tr('还没有订阅')}</p>
    <p class="empty__body">{tr('添加一个网站、RSS 地址或 GitHub 仓库，或者从其他阅读器导入 OPML 文件')}</p>
    <div class="empty__actions">
      <button type="button" class="btn btn--primary" onclick={() => shell.open('add')}
        ><Icon id="plus" /><span class="btn__label">{tr('添加订阅')}</span></button
      >
      <a class="btn" href="/settings/opml"><Icon id="file-up" /><span class="btn__label">{tr('导入 OPML')}</span></a>
    </div>
  </div>
{:else}
<div class="filterbar">
  <span class="search"
    ><Icon id="search" cls="search__icon" /><input
      class="input search__input"
      type="text"
      role="searchbox"
      autocomplete="off"
      spellcheck="false"
      aria-label={tr('筛选订阅')}
      placeholder={tr('按标题或网址筛选')}
      bind:value={query}
      bind:this={search}
    /></span
  >
  <span class="sr" id="ff-folder-label">{trc('field', '文件夹')}</span>
  <Dropdown id="ff-folder" cls="dd--filter" options={folderFilter} bind:value={folder} onchange={() => edit(null)} />
  <div class="tabs" role="group" aria-label={tr('状态')}>
    <button type="button" class="tabs__item" aria-pressed={!problemsOnly} onclick={() => (kept = null)}>{tr('全部')}</button>
    <button
      type="button"
      class="tabs__item"
      aria-pressed={problemsOnly}
      aria-label={data.problems.length ? tr('{n} 个订阅异常', { n: data.problems.length }) : undefined}
      onclick={() => (kept = problemIds(data.feeds))}
      >{tr('异常')}{#if data.problems.length}<span class="tabs__dot" aria-hidden="true"></span>{/if}</button
    >
  </div>
</div>
{#if groups.length || receipts.length}
  <ul class="table">
    {@render receiptRows('top')}
    {#each groups as g (g.key)}
      {@const open = !folded[g.key]}
      {@const n = g.feeds.filter((f) => sel[f.id]).length}
      <li class="table__group">
        <input
          type="checkbox"
          class="box"
          checked={n > 0 && n === g.feeds.length}
          indeterminate={n > 0 && n < g.feeds.length}
          disabled={!g.feeds.length}
          aria-label={tr('选择「{name}」中的全部订阅', { name: g.name })}
          onchange={(ev) => pickGroup(g.feeds, ev.currentTarget.checked)}
        />
        <button type="button" class="table__fold" aria-expanded={open} onclick={() => (folded[g.key] = open)}
          ><Icon id="chevron-right" /><span>{g.name}</span><span class="count">{g.feeds.length}</span></button
        >
        {#if n && n < g.feeds.length}<span class="table__picked">{tr('已选 {n} 个', { n })}</span>{/if}
      </li>
      {@render receiptRows(g.key)}
      {#if open}
        {#each g.feeds as f (f.id)}
          {@const editingThis = editing === f.id}
          {@const st = feedState(f)}
          {@const note = flashes[`f${f.id}`]}
          {@const when = f.last_success_at == null ? '' : relative(f.last_success_at)}
          <li class="table__row table__row--feed" class:is-off={!f.enabled} class:is-open={editingThis} class:is-picked={sel[f.id]}>
            <input
              type="checkbox"
              class="box"
              checked={!!sel[f.id]}
              aria-label={tr('选择 {name}', { name: f.title })}
              onchange={(ev) => pickGroup([f], ev.currentTarget.checked)}
            />
            <FeedIcon feed={f} />
            <div class="table__main">
              <div class="table__title">
                <a class="table__name" href="/feed/{f.id}" dir="auto">{f.title}</a>
                {#if f.github}<span class="tag">GitHub</span>{/if}
                {#if f.github?.private}<span class="tag tag--warn">{tr('非公开')}</span>{/if}
              </div>
              <!-- a result just shown takes this line for a few seconds, in the same place on every width -->
              <div class="table__sub" class:table__sub--note={!!note}>
                {#if note}
                  <span class="status status--ok"><span class="status__dot" aria-hidden="true"></span><span class="status__text">{note}</span></span>
                {:else}
                  <span class="table__host">{hostname(f.url)}</span>
                  <!-- what the row needs: where it comes from and what is wrong; its settings are in the editor -->
                  {#if st.reason}<span class="table__why table__why--{st.kind}">{st.reason}</span>{/if}
                {/if}
              </div>
              <span class="table__state status {STATUS_CLASS[st.kind]}"
                ><span class="status__dot" aria-hidden="true"></span><span class="status__text">{st.label}</span></span
              >
              <span class="table__when"
                >{#if when}<span class="sr">{tr('上次成功 {success}', { success: when })}</span><span aria-hidden="true">{when}</span>{/if}</span
              >
            </div>
            <div class="table__actions">
              {#if f.enabled}
                <IconButton icon="refresh" label={tr('刷新 {name}', { name: f.title })} busy={busy[f.id]} onclick={() => refresh(f)} />
              {:else}
                <IconButton icon="play" label={tr('恢复抓取 {name}', { name: f.title })} busy={busy[f.id]} onclick={() => refresh(f, true)} />
              {/if}
              <IconButton icon="edit" label={tr('编辑 {name}', { name: f.title })} aria-expanded={editingThis} data-edit={f.id} onclick={() => edit(f)} />
            </div>
            {#if editingThis}
              <FeedEditor
                feed={f}
                onclose={(saved) => {
                  // a late save must not shut the editor of another feed opened meanwhile
                  if (editing === f.id) editing = null;
                  if (saved) void focusEdit(f.id);
                }}
                ongone={(gone) => {
                  // the unsubscribed feed's editor closes; one opened meanwhile for another feed stays
                  if (editing === gone.id) editing = null;
                  receipt([gone], groupKey(gone));
                }}
              />
            {/if}
          </li>
        {/each}
      {/if}
    {/each}
  </ul>
{:else}
  <div class="empty empty--inline">
    <Icon id="search" cls="empty__icon" />
    <p class="empty__title">{problemsOnly && !query.trim() && folder === 'all' ? tr('没有出错或已停用的订阅') : tr('没有匹配的订阅')}</p>
  </div>
{/if}
{/if}

<BulkBar
  {picked}
  onclear={() => {
    sel = {};
    search?.focus();
  }}
  ongone={(gone) => {
    if (editing != null && gone.some((f) => f.id === editing)) editing = null;
    receipt(gone, 'top');
  }}
/>
