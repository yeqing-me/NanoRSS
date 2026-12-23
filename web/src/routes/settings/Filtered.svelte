<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { api, sessionEpoch } from '../../lib/api/client';
  import type { FilteredEntry, MatchedRule } from '../../lib/api/types';
  import { errorText } from '../../lib/errors';
  import { tr } from '../../lib/i18n.svelte';
  import { filteredShown } from '../../lib/model/filtered.ts';
  import type { Opt } from '../../lib/options';
  import { data } from '../../lib/stores/data.svelte';
  import { announce, toast } from '../../lib/ui.svelte';
  import Confirm from '../../ui/Confirm.svelte';
  import Dropdown from '../../ui/Dropdown.svelte';
  import Icon from '../../ui/Icon.svelte';
  import Notice from '../../ui/Notice.svelte';
  import PageHead from '../../ui/PageHead.svelte';

  let items = $state<FilteredEntry[] | null>(null);
  let failed = $state<unknown>(null);
  let query = $state('');
  let feed = $state('all');
  let picked = $state<Record<number, boolean>>({});
  const feedFilter = $derived<Opt[]>([
    ['all', tr('全部订阅')],
    ...data.feeds.map((f): Opt => [String(f.id), f.title]),
  ]);
  const list = $derived(items ? filteredShown(items, { query, feed }) : []);
  const pickedIds = $derived(list.filter((item) => picked[item.id]).map((item) => item.id));

  $effect(() => {
    const now = list;
    untrack(() => {
      for (const id of Object.keys(picked)) {
        if (!now.some((item) => item.id === Number(id))) delete picked[Number(id)];
      }
    });
  });

  function targetLabel(target: string): string {
    const labels: Record<string, string> = {
      title_content: tr('标题/正文'),
      title: tr('标题'),
      content: tr('正文'),
      author: tr('作者'),
      url: tr('链接'),
      github_repo: tr('仓库'),
      github_kind: tr('类型'),
      github_branch: tr('分支'),
    };
    return labels[target] ?? target;
  }
  function ruleLabel(rule: MatchedRule): string {
    const verb = rule.match === 'contains' ? tr('命中') : tr('不包含');
    return `${targetLabel(rule.target)} ${verb} ${rule.matched}`;
  }

  async function removePicked(): Promise<void> {
    const ids = [...pickedIds];
    if (!ids.length) return;
    const epoch = sessionEpoch;
    try {
      const { deleted } = await api<{ deleted: number }>('POST', '/filtered/delete', { ids });
      if (epoch !== sessionEpoch) return;
      const gone = new Set(ids);
      items = items?.filter((item) => !gone.has(item.id)) ?? null;
      for (const id of ids) delete picked[id];
      announce(tr('已删除 {n} 条已过滤文章', { n: deleted }));
    } catch (e) {
      if (epoch === sessionEpoch) toast(errorText(e));
    }
  }

  onMount(() => {
    const epoch = sessionEpoch;
    void api<FilteredEntry[]>('GET', '/filtered')
      .then((rows) => {
        if (epoch === sessionEpoch) items = rows;
      })
      .catch((e: unknown) => {
        if (epoch === sessionEpoch) failed = e;
      });
  });
</script>

<PageHead title={tr('已过滤')} />
{#if failed}
  <Notice kind="danger" role="alert" body={errorText(failed)} />
{:else if items == null}
  <p class="muted" role="status">{tr('加载中…')}</p>
{:else if !items.length}
  <div class="empty empty--inline">
    <Icon id="eye-off" cls="empty__icon" />
    <p class="empty__title">{tr('没有被过滤的文章')}</p>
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
        aria-label={tr('筛选已过滤文章')}
        placeholder={tr('按标题或网址筛选')}
        bind:value={query}
      /></span
    >
    <span class="sr" id="filtered-feed-label">{tr('订阅')}</span>
    <Dropdown id="filtered-feed" cls="dd--filter" options={feedFilter} bind:value={feed} />
    <Confirm
      key="filtered-delete"
      cls="btn btn--danger"
      confirm={tr('确认删除')}
      note={tr('{n} 条已过滤文章会从列表中删除', { n: pickedIds.length })}
      disabled={!pickedIds.length}
      run={removePicked}>{tr('删除')}</Confirm
    >
  </div>
  {#if list.length}
    <ul class="table">
      {#each list as item (item.id)}
        {@const rule = item.matched_rule ? ruleLabel(item.matched_rule) : ''}
        <li class="table__row table__row--center" class:is-picked={!!picked[item.id]}>
          <input
            type="checkbox"
            class="box"
            checked={!!picked[item.id]}
            aria-label={tr('选择 {name}', { name: item.title })}
            onchange={(ev) => {
              if (ev.currentTarget.checked) picked[item.id] = true;
              else delete picked[item.id];
            }}
          />
          <div class="table__main">
            <div class="table__title">
              {#if item.url}
                <a class="table__name" href={item.url} target="_blank" rel="noopener noreferrer" dir="auto">{item.title}</a>
              {:else}
                <span class="table__name" dir="auto">{item.title}</span>
              {/if}
            </div>
            {#if item.url}
              <div class="table__sub">
                <a class="table__url" href={item.url} target="_blank" rel="noopener noreferrer" dir="auto">{item.url}</a>
              </div>
            {/if}
          </div>
          <div class="table__side">
            {#if rule}<span class="table__rule" dir="auto" title={rule}>{rule}</span>{/if}
            <a class="table__feed" href="/settings/feeds?edit={item.feed_id}" dir="auto">{item.feed_title}</a>
          </div>
        </li>
      {/each}
    </ul>
  {:else}
    <div class="empty empty--inline">
      <Icon id="search" cls="empty__icon" />
      <p class="empty__title">{tr('没有匹配的文章')}</p>
    </div>
  {/if}
{/if}
