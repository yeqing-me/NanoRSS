<script lang="ts">
  import { onMount } from 'svelte';
  import { api, sessionEpoch } from '../../lib/api/client';
  import type { FilteredEntry } from '../../lib/api/types';
  import { errorText } from '../../lib/errors';
  import { tr } from '../../lib/i18n.svelte';
  import Icon from '../../ui/Icon.svelte';
  import Notice from '../../ui/Notice.svelte';
  import PageHead from '../../ui/PageHead.svelte';

  let items = $state<FilteredEntry[] | null>(null);
  let failed = $state<unknown>(null);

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
  <ul class="filtered">
    {#each items as item (item.id)}
      <li class="filtered__row">
        <div class="filtered__main">
          {#if item.url}
            <a class="filtered__title" href={item.url} target="_blank" rel="noopener noreferrer" dir="auto">{item.title}</a>
            <a class="filtered__url" href={item.url} target="_blank" rel="noopener noreferrer" dir="auto">{item.url}</a>
          {:else}
            <span class="filtered__title" dir="auto">{item.title}</span>
          {/if}
        </div>
        <a class="filtered__feed" href="/settings/feeds?edit={item.feed_id}" dir="auto">{item.feed_title}</a>
      </li>
    {/each}
  </ul>
{/if}
