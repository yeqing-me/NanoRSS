<script lang="ts">
  // One subscription's editor, inside its row: the form, a test fetch that saves nothing, and unsubscribing, which
  // is confirmed in place. It exists only while the row is open, so its state starts fresh every time.
  import { onDestroy, tick, untrack } from 'svelte';
  import { api, ApiError, sessionEpoch } from '../../lib/api/client';
  import type { Feed, FeedTest } from '../../lib/api/types';
  import { errorText } from '../../lib/errors';
  import { relative } from '../../lib/format';
  import { tr, trc } from '../../lib/i18n.svelte';
  import { latest } from '../../lib/model/async.ts';
  import { feedForm, feedPatch, followsSave, hasProblem, intervalFixed, intervalFor, moved, testBody, trimmed } from '../../lib/model/feeds.ts';
  import { sameFilter, validFilterExpr } from '../../lib/model/filter.ts';
  import { busy, IDLE, type EditorOp } from '../../lib/model/ops.ts';
  import { folderOptions, networkOptions, type Opt } from '../../lib/options';
  import { data } from '../../lib/stores/data.svelte';
  import { announce, arm, armed, flash, toast } from '../../lib/ui.svelte';
  import { Validator } from '../../lib/validate.svelte';
  import { errorHint, feedStatus } from '../../reader/status';
  import Dropdown from '../../ui/Dropdown.svelte';
  import Field from '../../ui/Field.svelte';
  import Icon from '../../ui/Icon.svelte';
  import IconButton from '../../ui/IconButton.svelte';
  import Notice from '../../ui/Notice.svelte';
  import NumInput from '../../ui/NumInput.svelte';
  import Rich from '../../ui/Rich.svelte';

  let {
    feed: f,
    onclose,
    ongone,
  }: {
    feed: Feed;
    /** Close the editor; `saved` gives the focus back to the row's Edit button. */
    onclose: (saved?: boolean) => void;
    /** The feed was unsubscribed: it is gone from the lists already. */
    ongone: (f: Feed) => void;
  } = $props();

  const key = $derived(`unsub${f.id}`);
  const v = new Validator();
  let form = $state<HTMLFormElement>();
  // The feed as the form was opened with it: a save names what differs from this (see `feedPatch`), never what the
  // server changed meanwhile (an automatic pause, a bulk move), which `f` follows.
  const opened = untrack(() => ({ ...f }));
  let ed = $state(feedForm(opened));
  // The interval is adaptive (the server follows how often the feed updates) or a fixed number of minutes. A fixed
  // one starts from the default interval; the minutes box keeps its place either way, switched off when adaptive.
  // The mode is read off the value, never stored beside it: a cleared box (0) is still a fixed interval.
  const fixed = $derived(intervalFixed(ed));
  function intervalMode(mode: string): void {
    ed.interval = intervalFor(mode === 'fixed', data.settings?.default_interval);
  }
  // Saving and unsubscribing exclude each other: while one runs the other's controls are off.
  let op = $state<EditorOp>(IDLE);
  let unsubFailed = $state(false);
  // the result of trying the form once without saving (see `testFetch`)
  let tested = $state<FeedTest | 'running' | null>(null);
  let ferrors = $state<Record<number, string>>({});
  /** Only the latest test of the form as it is now may say its result. */
  const tests = latest();
  // The server may answer after this editor was closed, or after another feed's was opened.
  let open = true;
  onDestroy(() => {
    open = false;
    tests.cancel();
  });

  // A result describes what was tried: once the address, network or User-Agent changes it is no longer about the
  // form, and a test still on its way will not say anything.
  function untested(): void {
    tests.cancel();
    tested = null;
  }
  /** Fetch once with the address, network and User-Agent as the form has them now; nothing is saved. */
  async function testFetch(): Promise<void> {
    if (tested === 'running') return;
    // only what a test tries has to be valid (an interval being typed is not its business)
    if (!v.check(form, ['ef-url', 'ef-ua'])) return untested();
    const current = tests.begin();
    const epoch = sessionEpoch;
    tested = 'running';
    try {
      const result = await api<FeedTest>('POST', `/feeds/${f.id}/test`, testBody(ed, f));
      if (open && current() && epoch === sessionEpoch) tested = result;
    } catch (e) {
      if (!open || !current() || epoch !== sessionEpoch) return;
      tested = null;
      toast(errorText(e));
    }
  }
  function testText(t: FeedTest): string {
    if (t.ok) return tr('可以正常抓取（HTTP {status} · {ms} ms）', { status: String(t.status), ms: t.elapsed_ms });
    const said =
      t.error && t.status
        ? tr('有响应（HTTP {status}），但内容不是有效的 RSS、Atom 或 JSON Feed', { status: String(t.status) })
        : (t.error ?? tr('站点返回 HTTP {status}（{ms} ms）', { status: String(t.status), ms: t.elapsed_ms }));
    return errorHint(t.error ?? `HTTP ${t.status}`) ? `${said}。${tr('换一种网络或 User-Agent 再试')}` : said;
  }

  const filterMatches = (): Opt[] => [
    ['contains', tr('包含')],
    ['not_contains', tr('不包含')],
  ];

  function filterTargets(): Opt[] {
    const targets: Opt[] = [
      ['title_content', tr('标题/正文')],
      ['title', tr('标题')],
      ['content', tr('正文')],
      ['author', tr('作者')],
      ['url', tr('链接')],
    ];
    if (f.github) targets.push(['github_repo', tr('仓库')], ['github_kind', tr('类型')], ['github_branch', tr('分支')]);
    return targets;
  }

  function filterProblems(): Record<number, string> {
    const out: Record<number, string> = {};
    if (!ed.filter.enabled) return out;
    ed.filter.rules.forEach((rule, i) => {
      const value = rule.value.trim();
      if (!value) out[i] = tr('请输入关键词表达式');
      else if (!validFilterExpr(value)) out[i] = tr('表达式无效');
    });
    return out;
  }

  function addFilterRule(): void {
    ed.filter.rules.push({ target: 'title_content', match: 'contains', value: '' });
    void tick().then(() => document.getElementById(`ef-filter-value-${ed.filter.rules.length - 1}`)?.focus());
  }

  function removeFilterRule(index: number): void {
    ed.filter.rules = ed.filter.rules.filter((_, i) => i !== index);
    ferrors = {};
  }

  function clearFilterError(index: number): void {
    if (ferrors[index]) delete ferrors[index];
  }

  function save(ev: SubmitEvent): void {
    ev.preventDefault();
    if (busy(op) || !v.check(form)) return;
    ferrors = filterProblems();
    const bad = Object.keys(ferrors).map(Number);
    if (bad.length) {
      void tick().then(() => document.getElementById(`ef-filter-value-${Math.min(...bad)}`)?.focus());
      return;
    }
    const sent = trimmed(ed);
    const was = opened;
    const epoch = sessionEpoch;
    // only what changed is sent; nothing changed is nothing to save
    const body = feedPatch(sent, was);
    if (!Object.keys(body).length) return onclose(true);
    op = { is: 'saving' };
    void (async () => {
      try {
        const saved = await api<Feed>('PATCH', `/feeds/${was.id}`, body);
        if (epoch !== sessionEpoch) return;
        data.putFeed(saved);
        if (!sameFilter(sent.filter, was.filter)) void data.loadCounters();
        if (open) onclose(true);
        // a new address, route or User-Agent, or a resumed feed, is fetched right away: follow it to its result
        if (followsSave(saved, sent, was)) data.watchFetches();
        flash(`f${was.id}`, moved(sent, was) ? tr('已保存，正在从新地址抓取') : tr('已保存'));
      } catch (e) {
        if (epoch !== sessionEpoch) return;
        // the address field is this editor's: when it is no longer on screen the reason is said in passing
        if (open && e instanceof ApiError && (e.code === 'duplicate' || e.code === 'invalid_url'))
          v.fail('ef-url', e.code === 'duplicate' ? tr('已经订阅了这个地址') : errorText(e));
        else toast(errorText(e));
      } finally {
        op = IDLE;
      }
    })();
  }

  // Unsubscribing is confirmed in place; the page leaves a receipt where the row was.
  function unsubscribe(): void {
    // the confirming press, past the guard, once: from here until the answer the question stays as it is
    if (busy(op) || !arm.start(key)) return;
    const gone = f;
    const epoch = sessionEpoch;
    op = { is: 'deleting' };
    void (async () => {
      try {
        await api('DELETE', `/feeds/${gone.id}`);
        if (epoch !== sessionEpoch) return;
        data.removeFeeds([gone]);
        void data.loadCounters();
        ongone(gone);
        announce(tr('已退订「{name}」，文章已删除', { name: gone.title }));
      } catch (e) {
        if (epoch !== sessionEpoch) return;
        unsubFailed = true;
        void tick().then(() => document.querySelector<HTMLElement>('.table__edit [data-unsub]')?.focus());
        announce(tr('退订失败：{error}', { error: errorText(e) }));
      } finally {
        op = IDLE;
        arm.finish(`unsub${gone.id}`);
      }
    })();
  }
</script>

<form method="post" novalidate class="table__edit" bind:this={form} use:v.attach onsubmit={save}>
  {#if unsubFailed}
    <Notice kind="danger" role="alert" title={tr('退订失败')} body={tr('订阅没有变化，可以再试一次')} />
  {/if}
  {#if hasProblem(f)}
    <!-- a paused feed says what stopped it too, and what to try: the same advice as a failing one -->
    <Notice kind={f.enabled ? 'danger' : 'warn'} title={feedStatus(f).text} body={errorHint(f.last_error) || null}
      >{#if !f.enabled && f.last_error}<span>{tr('最后一次错误：{error}', { error: f.last_error })}</span>{/if}<span
        >{tr('上次成功 {success} · 上次尝试 {attempt}', { success: relative(f.last_success_at), attempt: relative(f.last_fetched_at) })}</span
      ></Notice
    >
  {:else}
    <p class="table__editmeta">
      {tr('上次成功 {success}', { success: relative(f.last_success_at) })}<span aria-hidden="true">·</span>{tr('下次 {time}', {
        time: relative(f.next_fetch_at),
      })}
    </p>
  {/if}
  <div class="formgrid">
    <div class="formgrid__wide">
      <Field
        id="ef-url"
        label={tr('订阅地址')}
        hint={f.github ? tr('由 GitHub 仓库决定，不能修改') : f.nodeseek ? tr('由 NodeSeek 驱动决定，不能修改') : tr('修改后会立即重新抓取，已有文章保留')}
        error={v.errors['ef-url']}
      >
        <input
          class="input input--mono"
          id="ef-url"
          name="url"
          type="url"
          inputmode="url"
          maxlength="8192"
          required
          readonly={!!f.github || !!f.nodeseek}
          autocorrect="off"
          autocapitalize="none"
          spellcheck="false"
          bind:value={ed.url}
          oninput={untested}
        />
      </Field>
    </div>
    <!-- what an empty box means is said in the hint, never as a placeholder that looks like a value -->
    <Field id="ef-title" label={tr('标题')} hint={tr('留空则使用订阅自带的标题')}>
      <input class="input" id="ef-title" name="title" maxlength="300" bind:value={ed.title} />
    </Field>
    <Field id="ef-folder" label={trc('field', '文件夹')}><Dropdown id="ef-folder" options={folderOptions()} bind:value={ed.folder} /></Field>
    <Field id="ef-net" label={tr('网络')}><Dropdown id="ef-net" options={networkOptions()} bind:value={ed.net} onchange={untested} /></Field>
    <Field id="ef-interval" label={tr('抓取间隔')} hint={tr('自适应会按订阅的更新频率调整')} error={v.errors['ef-interval']}>
      <div class="inlinerow interval">
        <label class="sr" for="ef-interval-mode" id="ef-interval-mode-label">{tr('抓取间隔方式')}</label>
        <Dropdown
          id="ef-interval-mode"
          options={[
            ['auto', tr('自适应')],
            ['fixed', tr('固定间隔')],
          ]}
          value={fixed ? 'fixed' : 'auto'}
          onchange={intervalMode}
        />
        <!-- an emptied box is a fixed interval waiting for its number (0), not a switch back to adaptive -->
        <NumInput
          id="ef-interval"
          unit={tr('分钟')}
          min="1"
          max="1440"
          required={fixed}
          disabled={!fixed}
          bind:value={() => ed.interval || null, (n) => (ed.interval = n ?? 0)}
        />
      </div>
    </Field>
    <div class="formgrid__wide">
      <Field id="ef-ua" label="User-Agent" hint={tr('留空则跟随默认设置')} error={v.errors['ef-ua']}>
        <input
          class="input input--mono"
          id="ef-ua"
          name="user_agent"
          maxlength="512"
          pattern="[ -~]*"
          data-pattern-msg={tr('只能使用英文字母、数字和常见符号')}
          autocorrect="off"
          autocapitalize="none"
          spellcheck="false"
          bind:value={ed.ua}
          oninput={untested}
        />
      </Field>
      {#if data.settings}
        <p class="formgrid__note">
          <Rich text={tr('默认设置：{ua}')}><code>{f.nodeseek ? data.settings.nodeseek_user_agent : (data.settings.user_agent ?? data.settings.default_user_agent)}</code></Rich>
        </p>
      {/if}
    </div>
  </div>
  <div class="kfilter">
    <div class="kfilter__head">
      <span class="kfilter__title">{tr('关键词过滤')}</span>
      <div class="kfilter__headacts">
        <label class="check kfilter__toggle"
          ><input type="checkbox" role="switch" class="switch" name="filter_enabled" bind:checked={ed.filter.enabled} onchange={() => (ferrors = {})} /><span
            class="check__text"><span class="check__label">{tr('启用')}</span></span
          ></label
        >
        {#if ed.filter.enabled}
          <button type="button" class="btn btn--sm" onclick={addFilterRule}><Icon id="plus" /><span class="btn__label">{tr('添加')}</span></button>
        {/if}
      </div>
    </div>
    {#if ed.filter.enabled && ed.filter.rules.length}
      <div class="kfilter__body">
        {#each ed.filter.rules as rule, i (i)}
          <div class="kfilter__row">
            <Dropdown id={`ef-filter-target-${i}`} options={filterTargets()} bind:value={rule.target} />
            <Dropdown id={`ef-filter-match-${i}`} options={filterMatches()} bind:value={rule.match} />
            <div class="kfilter__exprwrap">
              <label class="sr" for={`ef-filter-value-${i}`}>{tr('关键词表达式')}</label>
              <textarea
                class="input kfilter__expr"
                id={`ef-filter-value-${i}`}
                rows="1"
                maxlength="1024"
                autocomplete="off"
                autocorrect="off"
                autocapitalize="none"
                spellcheck="false"
                aria-invalid={ferrors[i] ? 'true' : undefined}
                aria-describedby={ferrors[i] ? `ef-filter-value-${i}-error` : undefined}
                bind:value={rule.value}
                oninput={() => clearFilterError(i)}
              ></textarea>
              {#if ferrors[i]}
                <p class="field__error" id={`ef-filter-value-${i}-error`}><Icon id="alert" /><span>{ferrors[i]}</span></p>
              {/if}
            </div>
            <IconButton icon="minus" label={tr('移除')} onclick={() => removeFilterRule(i)} />
          </div>
        {/each}
      </div>
    {/if}
  </div>
  <label class="check"
    ><input type="checkbox" role="switch" class="switch" name="enabled" bind:checked={ed.enabled} /><span class="check__text"
      ><span class="check__label">{tr('启用抓取')}</span>{#if !f.enabled}<span class="check__hint">{tr('恢复启用会清除自动暂停并立即抓取')}</span>{/if}</span
    ></label
  >
  {#if !f.github && f.nodeseek?.mode !== 'web'}
    <label class="check"
      ><input type="checkbox" role="switch" class="switch" name="fulltext" bind:checked={ed.fulltext} /><span class="check__text"
        ><span class="check__label">{tr('自动抓取全文')}</span><span class="check__hint"
          >{tr('默认使用订阅自带的内容。开启后，每篇新文章都会打开原网页提取正文，适合只给摘要的订阅。')}</span
        ></span
      ></label
    >
  {/if}
  <!-- try the form once before saving; the result has two lines of room from the start, so nothing below moves -->
  {#if f.nodeseek?.mode !== 'web'}
  <div class="formtest">
    <button
      type="button"
      class="btn"
      aria-busy={tested === 'running' || undefined}
      aria-disabled={tested === 'running' || undefined}
      onclick={testFetch}><Icon id="activity" /><span class="btn__label">{tr('测试抓取')}</span></button
    >
    <p class="formtest__result status" class:status--ok={tested !== 'running' && tested?.ok} class:status--danger={tested !== 'running' && tested?.ok === false} role="status">
      {#if tested === 'running'}
        <span class="spinner" aria-hidden="true"></span><span class="formtest__text">{tr('测试中…')}</span>
      {:else if tested}
        <span class="status__dot" aria-hidden="true"></span><span class="formtest__text">{testText(tested)}</span>
      {:else}
        <span class="formtest__text">{tr('用上面填写的地址、网络和 User-Agent 抓取一次，不会保存')}</span>
      {/if}
    </p>
  </div>
  {/if}
  {#if arm.is(key)}
    <!-- armed, the whole action row becomes the one question; Save and Cancel come back when it is answered -->
    <div
      class="formactions formactions--armed"
      role="group"
      aria-label={tr('确认退订')}
      use:armed={{
        refocus: () => void tick().then(() => document.querySelector<HTMLElement>('.table__edit [data-unsub]')?.focus()),
        running: () => op.is === 'deleting',
      }}
    >
      <span class="arm__note">{tr('退订后，它的文章和阅读记录会一并删除')}</span>
      <span class="spacer"></span>
      <button type="button" class="btn arm__cancel" aria-disabled={op.is === 'deleting' || undefined} onclick={() => op.is !== 'deleting' && arm.clear()}>{tr('取消')}</button>
      <button
        type="button"
        class="btn btn--danger-solid arm__go"
        aria-busy={op.is === 'deleting' || undefined}
        aria-disabled={op.is === 'saving' || undefined}
        onclick={unsubscribe}>{tr('确认退订')}</button
      >
    </div>
  {:else}
    <div class="formactions">
      <button
        type="button"
        class="btn btn--danger"
        data-unsub
        aria-disabled={op.is === 'saving' || undefined}
        onclick={() => {
          if (busy(op)) return;
          unsubFailed = false;
          arm.set(key);
        }}
      >{tr('退订')}</button>
      <span class="spacer"></span>
      <button type="button" class="btn" onclick={() => onclose()}>{tr('取消')}</button>
      <button class="btn btn--primary" aria-busy={op.is === 'saving' || undefined} aria-disabled={op.is === 'deleting' || undefined}>{tr('保存')}</button>
    </div>
  {/if}
</form>
