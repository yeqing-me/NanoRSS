<script lang="ts">
  // Privacy settings: the Referer whitelist, one host name per row. Adding a row focuses its input; removing the
  // last row leaves a blank one so the list never becomes an empty card.
  import { tick } from 'svelte';
  import { api, sessionEpoch } from '../../lib/api/client';
  import type { Settings } from '../../lib/api/types';
  import { errorText } from '../../lib/errors';
  import { tr } from '../../lib/i18n.svelte';
  import { privacyForm, privacyHosts, sameHosts } from '../../lib/model/privacy.ts';
  import { data } from '../../lib/stores/data.svelte';
  import { drafts } from '../../lib/stores/drafts.svelte';
  import { entries } from '../../lib/stores/entries.svelte';
  import { Task } from '../../lib/task.svelte';
  import { toast } from '../../lib/ui.svelte';
  import { Validator } from '../../lib/validate.svelte';
  import Group from '../../ui/Group.svelte';
  import Icon from '../../ui/Icon.svelte';
  import IconButton from '../../ui/IconButton.svelte';
  import PageHead from '../../ui/PageHead.svelte';
  import Savebar from '../../ui/Savebar.svelte';

  interface Row {
    id: number;
    value: string;
  }

  const HOST_PATTERN = String.raw`[A-Za-z0-9]([A-Za-z0-9\-]{0,61}[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9\-]{0,61}[A-Za-z0-9])?)*`;
  const inputId = (id: number): string => `ref-${id}`;

  const v = new Validator();
  let root = $state<HTMLElement>();
  let saveText = $state<HTMLElement>();
  const saving = new Task();
  let nextId = 1;
  const makeRow = (value = ''): Row => ({ id: nextId++, value });
  const initial = drafts.get('privacy') ?? privacyForm(data.settings!);
  let rows = $state<Row[]>(initial.length ? initial.map((value) => makeRow(value)) : [makeRow()]);
  const base = $derived(privacyForm(data.settings!));
  const dirty = $derived(!sameHosts(rows.map((row) => row.value), base));

  $effect(() => {
    drafts.keep('privacy', dirty ? rows.map((row) => row.value) : null);
  });

  function fill(hosts: readonly string[]): void {
    rows = hosts.length ? hosts.map((value) => makeRow(value)) : [makeRow()];
  }

  async function add(): Promise<void> {
    const row = makeRow();
    rows = [...rows, row];
    await tick();
    document.getElementById(inputId(row.id))?.focus();
  }

  async function remove(id: number): Promise<void> {
    const at = rows.findIndex((row) => row.id === id);
    if (at < 0) return;
    rows = rows.filter((row) => row.id !== id);
    if (!rows.length) rows = [makeRow()];
    delete v.errors[inputId(id)];
    await tick();
    const next = rows[Math.min(at, rows.length - 1)];
    if (next) document.getElementById(inputId(next.id))?.focus();
  }

  function discard(): void {
    fill(base);
    v.reset();
    saveText?.focus();
  }

  function save(): void {
    if (!v.check(root)) return;
    const epoch = sessionEpoch;
    const hosts = privacyHosts(rows.map((row) => row.value));
    void saving.run(async () => {
      try {
        const saved = await api<Settings>('PATCH', '/settings', { referrer_whitelist: hosts });
        if (epoch !== sessionEpoch) return;
        data.settings = saved;
        fill(saved.referrer_whitelist);
        v.reset();
        // The open article may still carry the old policy: reopen it with what the server renders now.
        entries.close();
        saveText?.focus();
      } catch (e) {
        if (epoch === sessionEpoch) toast(errorText(e));
      }
    });
  }
</script>

<PageHead title={tr('隐私')} />
<div class="settings__set" bind:this={root} use:v.attach>
  <Group title={tr('携带 Referer 白名单')}>
    {#snippet badge()}
      <span class="group__action"><IconButton icon="plus" label={tr('添加')} onclick={add} /></span>
    {/snippet}
    <div class="reflist">
      {#each rows as row (row.id)}
        {@const id = inputId(row.id)}
        <div class="reflist__row">
          <div class="reflist__field">
            <label class="sr" for={id}>{tr('域名')}</label>
            <input
              class="input input--mono"
              id={id}
              type="text"
              maxlength="253"
              pattern={HOST_PATTERN}
              data-pattern-msg={tr('请输入有效的域名')}
              autocomplete="off"
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
              aria-invalid={v.errors[id] ? 'true' : undefined}
              aria-describedby={v.errors[id] ? `${id}-error` : undefined}
              bind:value={row.value}
            />
            {#if v.errors[id]}
              <p class="field__error" id="{id}-error"><Icon id="alert" /><span>{v.errors[id]}</span></p>
            {/if}
          </div>
          <IconButton icon="minus" label={tr('移除')} onclick={() => remove(row.id)} />
        </div>
      {/each}
    </div>
  </Group>
</div>
<Savebar {dirty} busy={saving.busy} ondiscard={discard} onsave={save} bind:text={saveText} />
