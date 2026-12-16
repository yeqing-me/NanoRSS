<script lang="ts">
  // The open article: toolbar (one tab stop, arrow keys move), header, sanitised content,
  // enclosures, prev/next pager and the phone action bar. Nothing open: a quiet placeholder.
  import type { EntryDetail, EntrySummary } from '../lib/api/types';
  import { bytes, dateTime, hostname, iso } from '../lib/format';
  import { fileName, isLongTitle } from '../lib/model/text.ts';
  import { tr } from '../lib/i18n.svelte';
  import { data } from '../lib/stores/data.svelte';
  import { media, MOD } from '../lib/ui.svelte';
  import Icon from '../ui/Icon.svelte';
  import IconButton from '../ui/IconButton.svelte';
  import Failure from '../ui/Failure.svelte';
  import FeedIcon from '../ui/FeedIcon.svelte';
  import Keys from '../ui/Keys.svelte';

  let {
    entry,
    detail,
    loading,
    loadError,
    onretry,
    prev,
    next,
    pos,
    total,
    more,
    zen,
    zenBtn = $bindable(),
    onstep,
    onclose,
    onread,
    onstar,
    onzen,
    full,
    fullBusy,
    fullError,
    onfull,
  }: {
    /** What the list knows about the open entry, or the entry itself once it is loaded. */
    entry: EntrySummary | null;
    detail: EntryDetail | null;
    /** The entry is on its way, or could not be read (the reason, without a full stop). */
    loading: boolean;
    loadError: string | null;
    onretry: () => void;
    prev?: EntrySummary;
    next?: EntrySummary;
    pos: number;
    /** Entries loaded so far; `more`: the list has further pages, so that is not the whole list. */
    total: number;
    more: boolean;
    zen: boolean;
    zenBtn?: HTMLButtonElement;
    onstep: (d: 1 | -1) => void;
    onclose: () => void;
    onread: () => void;
    onstar: () => void;
    onzen: () => void;
    /** The article's own page is shown instead of what the feed sent. */
    full: boolean;
    fullBusy: boolean;
    fullError: string | null;
    onfull: () => void;
  } = $props();

  const f = $derived(entry ? data.feedById.get(entry.feed_id) : undefined);
  const readLabel = $derived(entry?.read ? tr('标为未读') : tr('标为已读'));
  // the author is left out when it only repeats the feed's name
  const author = $derived(entry?.author && entry.author.trim() !== f?.title.trim() ? entry.author : '');
  // eight lines, in paragraphs of four (the stylesheet shortens every fourth)
  const SK = [0, 1, 2, 3, 4, 5, 6, 7];

  /* toolbar: one tab stop, arrow keys move between items (roving tabindex) */
  let bar = $state<HTMLElement>();
  const items = (): HTMLElement[] =>
    Array.from(bar?.querySelectorAll<HTMLElement>('button, a[href]') ?? []).filter(
      (b) => !(b as HTMLButtonElement).disabled && b.offsetParent !== null,
    );
  function rove(at?: HTMLElement): void {
    const list = items();
    const cur = at ?? list.find((b) => b === document.activeElement) ?? list.find((b) => b.tabIndex === 0) ?? list[0];
    for (const b of list) b.tabIndex = b === cur ? 0 : -1;
  }
  // the phone layout hides some of the bar's items (they move to the action bar at the bottom): the one tab stop
  // has to be an item that is shown, so crossing the breakpoint moves it too
  const narrow = media('(width < 48em)');
  $effect(() => {
    void [entry?.id, prev, next, zen, fullBusy, narrow.current];
    rove();
  });
  function keys(ev: KeyboardEvent): void {
    if (ev.altKey || ev.ctrlKey || ev.metaKey) return;
    const list = items();
    const i = list.indexOf(ev.target as HTMLElement);
    if (i < 0) return;
    const rtl = getComputedStyle(bar!).direction === 'rtl';
    const n = { ArrowRight: rtl ? i - 1 : i + 1, ArrowLeft: rtl ? i + 1 : i - 1, Home: 0, End: list.length - 1 }[ev.key];
    if (n == null) return;
    ev.preventDefault();
    const to = list[(n + list.length) % list.length]!;
    rove(to);
    to.focus();
  }
</script>

{#snippet pager(dir: 'prev' | 'next', n: EntrySummary | undefined)}
  <!-- nothing before (or after) this one: the slot stays empty -->
  {#if n}<button type="button" class="pager__link pager__link--{dir}" onclick={() => onstep(dir === 'next' ? 1 : -1)}
    ><span class="pager__label"
      >{#if dir === 'next'}{tr('下一篇')}<Icon id="arrow-right" />{:else}<Icon id="arrow-left" />{tr('上一篇')}{/if}</span
    ><span
      class="pager__title"
      dir="auto">{n.title || tr('（无标题）')}</span
    ></button
  >{:else}<span></span>{/if}
{/snippet}

{#snippet skeleton()}
  <p class="sr" role="status">{tr('正在加载文章…')}</p>
  <div class="prose-skeleton" aria-hidden="true">
    {#each SK as i (i)}<span class="skeleton"></span>{/each}
  </div>
{/snippet}

<article class="pane pane--article" aria-label={tr('文章')}>
  {#if !entry && (loading || loadError)}
    <!-- opened by its address and not in the list: nothing is known about it yet -->
    <div class="pane__scroll">
      <div class="article">
        {#if loadError}<Failure title={tr('无法加载这篇文章')} body={loadError} retry={onretry} />{:else}{@render skeleton()}{/if}
      </div>
    </div>
  {:else if !entry}
    <div class="blank">
      <Icon id="logo" cls="blank__mark" />
      {#if !data.feeds.length}
        <!-- nothing to read yet: no hints about moving through articles -->
        <p class="blank__title">{tr('添加订阅后，文章会显示在这里')}</p>
      {:else}
        <p class="blank__title">{tr('选择一篇文章开始阅读')}</p>
        {#if data.settings?.keyboard_shortcuts}
          <ul class="blank__keys">
            <li><span class="blank__k"><Keys keys={['j']} /></span><span>{tr('打开下一篇')}</span></li>
            <li><span class="blank__k"><Keys keys={[`${MOD}+K`]} /></span><span>{tr('搜索或跳转')}</span></li>
            <li><span class="blank__k"><Keys keys={['?']} /></span><span>{tr('全部快捷键')}</span></li>
          </ul>
        {/if}
      {/if}
    </div>
  {:else}
    {@const url = entry.url}
    <!-- svelte-ignore a11y_interactive_supports_focus -->
    <header class="artbar" role="toolbar" aria-label={tr('文章工具栏')} bind:this={bar} onkeydown={keys}>
      <button type="button" class="act back-btn" onclick={onclose}><Icon id="chevron-left" /><span class="btn__label">{tr('返回列表')}</span></button>
      <div class="artbar__nav">
        <IconButton icon="chevron-up" label={tr('上一篇')} key="k" disabled={!prev} onclick={() => onstep(-1)} />
        <IconButton icon="chevron-down" label={tr('下一篇')} key="j" disabled={!next} onclick={() => onstep(1)} />
        <!-- an entry that left the list (read, then the unread list reloaded) has no position in it -->
        <!-- the number loaded so far, with a "+" while more pages exist: never a total the list does not know -->
        <span class="artbar__pos">{#if pos}{pos} / {total}{more ? '+' : ''}{/if}</span>
      </div>
      <div class="artbar__acts">
        <button type="button" class="act" data-tip={readLabel} data-tip-key="m" aria-keyshortcuts="m" onclick={onread}
          ><Icon id={entry.read ? 'unread' : 'check'} /><span class="act__label">{readLabel}</span></button
        >
        <button
          type="button"
          class="act"
          class:is-on={entry.starred}
          aria-pressed={entry.starred}
          data-tip={entry.starred ? tr('取消星标') : tr('加星标')}
          data-tip-key="s"
          aria-keyshortcuts="s"
          onclick={onstar}><Icon id="star" /><span class="act__label">{tr('星标')}</span></button
        >
        {#if url}
          <!-- fetched from the article's own page on request; pressed while it is what is shown -->
          <button
            type="button"
            class="act full-btn"
            class:is-on={full}
            aria-pressed={full}
            aria-busy={fullBusy || undefined}
            data-tip={full ? tr('显示订阅原文') : tr('抓取全文')}
            data-tip-key="d"
            aria-keyshortcuts="d"
            onclick={onfull}
            >{#if fullBusy}<span class="spinner" aria-hidden="true"></span>{:else}<Icon id="file-text" />{/if}<span class="act__label">{tr('全文')}</span
            ></button
          >
          <a class="act" href={url} target="_blank" rel="noopener noreferrer" data-tip={tr('打开原文')} data-tip-key="v" aria-keyshortcuts="v"
            ><Icon id="external" /><span class="act__label">{tr('原文')}</span></a
          >
        {/if}
        <span class="artbar__sep" role="separator" aria-orientation="vertical"></span>
        <!-- the one way into and out of focus reading; pressed while it is on -->
        <IconButton icon="focus" label={tr('专注阅读')} key="f" cls="zen-btn" aria-pressed={zen} bind:el={zenBtn} onclick={onzen} />
      </div>
    </header>
    <!-- the bar is outside the scroller: the text scrolls under it -->
    <div class="pane__scroll">
    <div class="article">
      <header class="article__head">
        {#if f}<a class="article__feed" href="/feed/{f.id}"><FeedIcon feed={f} /><span dir="auto">{f.title}</span></a>{/if}
        <h1 class="article__title" class:article__title--long={isLongTitle(entry.title)} dir="auto">
          {#if url}<a href={url} target="_blank" rel="noopener noreferrer">{entry.title || tr('（无标题）')}</a>{:else}{entry.title || tr('（无标题）')}{/if}
        </h1>
        <p class="article__meta">
          {#if author}<span dir="auto">{author}</span>{/if}
          <time datetime={iso(entry.published_at ?? entry.sort_at)}>{dateTime(entry.published_at ?? entry.sort_at)}</time>
          {#if url}<span>{tr('来自')} <a href={url} target="_blank" rel="noopener noreferrer" dir="auto">{url}</a></span>{/if}
          {#if full}<span>{tr('已抓取全文')}</span>{/if}
        </p>
      </header>
      <!-- What the list knows (source, title, time) is shown at once. The text is a skeleton while it loads; when
           it cannot be read, the reason sits above the list's summary. -->
      {#if loadError}
        <Failure
          title={tr('无法加载这篇文章')}
          body={entry.summary_text ? tr('{error}。下面显示的是列表里的摘要。', { error: loadError }) : loadError}
          retry={onretry}
        />
      {/if}
      {#if fullError}
        <Failure title={tr('无法抓取全文')} body={tr('{error}。下面显示的仍是订阅提供的内容。', { error: fullError })} retry={onfull} />
      {/if}
      {#if loading}
        {@render skeleton()}
      {:else}
        <div class="prose" dir="auto">
          {#if full && detail?.full_html}
            <!-- both fields are sanitised by the server (ammonia) before storage -->
            {@html detail.full_html}
          {:else if detail?.content_html}
            {@html detail.content_html}
          {:else if entry.summary_text}<p>{entry.summary_text}</p>
          {:else if detail}<p class="muted">{tr('（没有正文）')}</p>
          {/if}
        </div>
      {/if}
      {#if entry.enclosures?.length}
        <section class="enclosures">
          <h2>{tr('附件')}</h2>
          <!-- a feed may list the same file twice: the position keeps the keys apart -->
          {#each entry.enclosures as x, i (`${i}\u0000${x.url}`)}
            <!-- the file's name first; its type, size and host are notes -->
            {@const name = fileName(x.url)}
            <a class="enclosure" href={x.url} target="_blank" rel="noopener noreferrer"
              ><Icon id="paperclip" /><span class="enclosure__name" dir="auto">{name || x.type || tr('附件')}</span
              >{#if name && x.type}<span class="muted">{x.type}</span>{/if}{#if x.length}<span class="muted">{bytes(x.length)}</span>{/if}<span
                class="muted">{hostname(x.url)}</span
              ></a
            >
          {/each}
        </section>
      {/if}
      <nav class="pager" aria-label={tr('文章导航')}>{@render pager('prev', prev)}{@render pager('next', next)}</nav>
    </div>
    </div>
    <nav class="mobile-actions" aria-label={tr('文章操作')}>
      <button type="button" class="mact" disabled={!prev} onclick={() => onstep(-1)}><Icon id="arrow-left" /><span>{tr('上一篇')}</span></button>
      <button type="button" class="mact" onclick={onread}><Icon id={entry.read ? 'unread' : 'check'} /><span>{readLabel}</span></button>
      <button type="button" class="mact" class:is-on={entry.starred} aria-pressed={entry.starred} onclick={onstar}
        ><Icon id="star" /><span>{tr('星标')}</span></button
      >
      {#if url}
        <a class="mact" href={url} target="_blank" rel="noopener noreferrer"><Icon id="external" /><span>{tr('原文')}</span></a>
      {:else}<span></span>{/if}
      <button type="button" class="mact" disabled={!next} onclick={() => onstep(1)}><Icon id="arrow-right" /><span>{tr('下一篇')}</span></button>
    </nav>
  {/if}
</article>
