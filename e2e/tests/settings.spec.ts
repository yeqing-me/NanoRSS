// Settings: forms that answer the first press, folder order, the save bar, unsaved settings, proxy passwords,
// signing out and in.
import { expect, test, PASSWORD, USER } from '../fixtures.ts';
import type { Page } from '@playwright/test';

test('one press on Save reports a missing address on its field', async ({ page, app }) => {
  await app.subscribe('a');
  // the error used to appear on mouse-down and move the button from under the pointer: the click was lost
  await page.goto('/settings/feeds');
  await page.locator('[data-edit]').first().click();
  await page.locator('#ef-url').fill('');
  await page.locator('form.table__edit .formactions .btn--primary').click();
  await expect(page.locator('#ef-url-error')).toBeVisible();
  await expect(page.locator('#ef-url')).toBeFocused();
  await page.locator('form.table__edit .formactions').getByRole('button', { name: '取消' }).click();
  await expect(page.locator('form.table__edit')).toHaveCount(0);
});

test('saving a feed shows its result in place, not an Illegal invocation toast', async ({ page, app }) => {
  await app.subscribe('a');
  await page.goto('/settings/feeds');
  await page.locator('[data-edit]').first().click();
  await page.locator('#ef-title').fill('Local Renamed');
  await page.locator('form.table__edit .formactions .btn--primary').click();
  await expect(page.getByText('已保存', { exact: true })).toBeVisible();
  await expect(page.getByText('Illegal invocation')).toHaveCount(0);
});

test('folders are reordered with one request, and an empty name does not cancel a rename', async ({ page }) => {
  await page.goto('/settings/folders');
  for (const name of ['Alpha', 'Beta']) {
    await page.locator('#new-folder').fill(name);
    await page.locator('#new-folder').press('Enter');
    await expect(page.locator('ul.table .table__name', { hasText: name })).toBeVisible();
  }
  const changes: string[] = [];
  page.on('request', (r) => {
    if (r.method() !== 'GET') changes.push(`${r.method()} ${new URL(r.url()).pathname}`);
  });
  await page.getByRole('button', { name: '下移 Alpha' }).click();
  await expect(page.locator('ul.table .table__name')).toHaveText(['Beta', 'Alpha']);
  await expect.poll(() => changes).toEqual(['PUT /api/v1/folders/order']);
  await page.reload();
  await expect(page.locator('ul.table .table__name')).toHaveText(['Beta', 'Alpha']);

  const row = page.locator('ul.table > li').nth(1);
  const rowBox = await row.boundingBox();
  expect(rowBox).not.toBeNull();
  const height = rowBox?.height ?? 0;
  expect(height).toBeGreaterThan(0);
  await page.getByRole('button', { name: '重命名 Alpha' }).click();
  const field = page.locator('ul.table input.input');
  await expect(field).toBeFocused();
  // the editor is as tall as the row's own actions: opening it does not change the row
  const openBox = await row.boundingBox();
  expect(openBox).not.toBeNull();
  expect(openBox?.height ?? 0).toBeCloseTo(height, 1);
  await field.fill('');
  await page.locator('ul.table form .btn--primary').click();
  await expect(field).toHaveAttribute('aria-invalid', 'true');
  await expect(field).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(field).toHaveCount(0);
  await expect(page.locator('ul.table .table__name')).toHaveText(['Beta', 'Alpha']);
});

test('an unsaved setting floats the save bar; Discard puts back exactly what was loaded', async ({ page }) => {
  await page.goto('/settings/general');
  const bar = page.locator('.savebar');
  const interval = await page.locator('#g-interval').inputValue();
  await expect(bar).not.toHaveClass(/is-dirty/);
  await page.locator('#g-page').fill('20');
  await expect(bar).toHaveClass(/is-dirty/);
  await bar.getByRole('button', { name: '放弃修改' }).click();
  await expect(bar).not.toHaveClass(/is-dirty/);
  // "Discard" used to divide the interval by 60 a second time
  await expect(page.locator('#g-interval')).toHaveValue(interval);
  await expect(page.locator('#g-page')).toHaveValue('50');
});

/** Would the browser ask before this page is closed or reloaded? */
const asksBeforeLeaving = (page: Page): Promise<boolean> =>
  page.evaluate(() => {
    const ev = new Event('beforeunload', { cancelable: true });
    window.dispatchEvent(ev);
    return ev.defaultPrevented;
  });

test('unsaved settings wait while another section is used, and the navigation says which section has them', async ({ page }) => {
  await page.goto('/settings/general');
  const general = page.locator('a.navitem[href="/settings/general"]');
  const mark = general.locator('.navitem__mark');
  await expect(mark).toHaveCount(0);
  expect(await asksBeforeLeaving(page)).toBe(false);
  await page.locator('#g-page').fill('20');
  await expect(mark).toHaveText('未保存');
  expect(await asksBeforeLeaving(page)).toBe(true);

  await page.locator('a.navitem[href="/settings/folders"]').click();
  await expect(page.locator('#new-folder')).toBeVisible();
  await expect(mark).toHaveText('未保存');
  await general.click();
  await expect(page.locator('#g-page')).toHaveValue('20');
  await expect(page.locator('.savebar')).toHaveClass(/is-dirty/);

  await page.locator('.savebar').getByRole('button', { name: '放弃修改' }).click();
  await expect(page.locator('#g-page')).toHaveValue('50');
  await expect(mark).toHaveCount(0);
  expect(await asksBeforeLeaving(page)).toBe(false);
});

test('a keyword filter hides matching entries and the filtered page links back to the feed editor', async ({ page, app }) => {
  await app.subscribe('a');
  await page.goto('/settings/feeds');
  await page.locator('[data-edit]').first().click();
  const filterSwitch = page.getByRole('switch', { name: '启用', exact: true });
  await expect(filterSwitch).not.toBeChecked();
  await filterSwitch.check();
  await page.getByRole('button', { name: '添加', exact: true }).click();
  await page.locator('#ef-filter-value-0').fill("'Weekly 12', 'weekly 12', 'Weekly 12'");
  await page.locator('form.table__edit .formactions .btn--primary').click();
  await expect(page.getByText('已保存', { exact: true })).toBeVisible();

  await page.goto('/settings/filtered');
  await expect(page.getByRole('link', { name: 'Local First Weekly 12' })).toBeVisible();
  const feedLink = page.getByRole('link', { name: 'Local First Weekly', exact: true });
  await expect(feedLink).toBeVisible();
  await feedLink.click();
  await expect(page).toHaveURL(/\/settings\/feeds\?edit=\d+$/);
  await expect(page.locator('#ef-filter-value-0')).toHaveValue("'Weekly 12'");
});

test('the filtered page is a table with search and a subscription picker', async ({ page, app }) => {
  const first = await app.subscribe('a');
  await app.api.patch(`/feeds/${first.id}`, {
    filter: { enabled: true, rules: [{ target: 'title', match: 'contains', value: "'Weekly 12'" }] },
  });
  const other = await app.api.post<{ id: number; title: string }>('/feeds', { url: `${app.origin.url}/feed/0` });
  await app.api.patch(`/feeds/${other.id}`, {
    filter: { enabled: true, rules: [{ target: 'title', match: 'contains', value: 'Synthetic 0' }] },
  });

  await page.goto('/settings/filtered');
  await expect(page.locator('ul.table')).toBeVisible();
  await expect(page.getByRole('link', { name: 'Local First Weekly 12' })).toBeVisible();
  await expect(page.getByRole('link', { name: other.title, exact: true }).first()).toBeVisible();

  const search = page.getByRole('searchbox', { name: '筛选已过滤文章' });
  await search.fill('weekly 12');
  await expect(page.getByRole('link', { name: 'Local First Weekly 12' })).toBeVisible();
  await expect(page.getByRole('link', { name: other.title, exact: true })).toHaveCount(0);
  await search.fill('no-such-title');
  await expect(page.getByText('没有匹配的文章')).toBeVisible();

  await search.fill('');
  await page.locator('#filtered-feed').click();
  await page.getByRole('option', { name: other.title, exact: true }).click();
  await expect(page.getByRole('link', { name: other.title, exact: true }).first()).toBeVisible();
  await expect(page.getByRole('link', { name: 'Local First Weekly 12' })).toHaveCount(0);

  await page.locator('#filtered-feed').click();
  await page.getByRole('option', { name: '全部订阅', exact: true }).click();
  const firstRow = page.locator('li.table__row', { has: page.getByRole('link', { name: 'Local First Weekly 12' }) });
  const side = firstRow.locator('.table__side');
  await expect(side.locator('.table__rule')).toHaveText("标题 命中 'Weekly 12'");
  await expect(side.locator('> *').first()).toHaveClass(/table__rule/);
  await expect(side.locator('> *').nth(1)).toHaveClass(/table__feed/);

  const del = page.getByRole('button', { name: '删除', exact: true });
  await expect(del).toBeDisabled();
  const rows = page.locator('li.table__row');
  const before = await rows.count();
  await firstRow.getByRole('checkbox').check();
  await expect(del).toBeEnabled();
  const otherRow = page.locator('li.table__row', { has: page.getByRole('link', { name: other.title, exact: true }) }).first();
  await otherRow.getByRole('checkbox').check();
  await del.click();
  // Confirm ignores presses within its guard window after arming.
  await page.waitForTimeout(500);
  await page.getByRole('button', { name: '确认删除', exact: true }).click();
  await expect(rows).toHaveCount(before - 2);
  await expect(page.getByRole('link', { name: 'Local First Weekly 12' })).toHaveCount(0);
});

test('the privacy page edits the Referer whitelist as a list', async ({ page }) => {
  await page.goto('/settings/proxies');
  await page.locator('a.navitem[href="/settings/privacy"]').click();
  await expect(page.getByRole('heading', { name: '隐私' })).toBeVisible();
  const hosts = page.getByLabel('域名');
  await expect(hosts).toHaveCount(1);
  await expect(hosts.nth(0)).toHaveValue('i.111666.best');
  await page.getByRole('button', { name: '添加' }).click();
  await expect(hosts).toHaveCount(2);
  await hosts.nth(0).fill('Img.Example.com');
  await hosts.nth(1).fill('cdn.example.com');
  await expect(page.locator('.savebar')).toHaveClass(/is-dirty/);
  await page.locator('.savebar').getByRole('button', { name: '保存' }).click();
  await expect(page.locator('.savebar')).not.toHaveClass(/is-dirty/);
  await page.reload();
  await expect(hosts).toHaveCount(2);
  await expect(hosts.nth(0)).toHaveValue('img.example.com');
  await expect(hosts.nth(1)).toHaveValue('cdn.example.com');

  // the remove button at the end of a row takes that row away
  await page.getByRole('button', { name: '移除' }).first().click();
  await expect(hosts).toHaveCount(1);
  await expect(hosts.nth(0)).toHaveValue('cdn.example.com');

  // an invalid host stays on its field with an error instead of being saved
  await hosts.nth(0).fill('not a host');
  await page.locator('.savebar').getByRole('button', { name: '保存' }).click();
  await expect(page.getByText('请输入有效的域名')).toBeVisible();
  await expect(hosts.nth(0)).toBeFocused();
});

test('the password of a proxy is removed only when that is asked for; an empty box keeps it', async ({ page }) => {
  await page.goto('/settings/proxies');
  await page.locator('.pagehead__actions .btn--primary').click();
  await page.locator('#px-name').fill('Local');
  await page.locator('#px-host').fill('127.0.0.1');
  await page.locator('#px-user').fill('reader');
  await page.locator('#px-pass').fill('made-up-secret');
  const save = page.locator('form.group .group__actions .btn--primary');
  await save.click();
  const row = page.locator('ul.table .table__row');
  await expect(row).toContainText('已设置密码');

  const edit = page.getByRole('button', { name: '编辑 Local' });
  await edit.click();
  await expect(page.getByRole('button', { name: '清除密码' })).toBeVisible();
  await save.click();
  await expect(page.locator('form.group')).toHaveCount(0);
  await expect(row).toContainText('已设置密码');

  await edit.click();
  const clear = page.getByRole('button', { name: '清除密码' });
  const clearBox = await clear.boundingBox();
  expect(clearBox).not.toBeNull();
  const width = clearBox?.width ?? 0;
  expect(width).toBeGreaterThan(0);
  await clear.click();
  // the same button, as wide as before, now takes the request back; nothing was sent yet
  const undo = page.getByRole('button', { name: '撤销' });
  await expect(undo).toBeFocused();
  const undoBox = await undo.boundingBox();
  expect(undoBox).not.toBeNull();
  expect(undoBox?.width ?? 0).toBeCloseTo(width, 1);
  await expect(page.locator('#px-pass')).toBeDisabled();
  await expect(page.locator('#px-pass-hint')).toHaveText('保存后清除原密码');
  await save.click();
  await expect(page.locator('form.group')).toHaveCount(0);
  await expect(row).not.toContainText('已设置密码');

  // nothing to remove: the button is not offered
  await edit.click();
  await expect(page.locator('#px-pass')).toBeEnabled();
  await expect(page.locator('form.group .swap')).toHaveCount(0);
  await page.locator('form.group .group__actions').getByRole('button', { name: '取消' }).click();
  await expect(page.locator('form.group')).toHaveCount(0);
});

test('signing out shows the sign-in page; signing in returns to the page one was on, without the unsaved settings', async ({ page }) => {
  await page.goto('/settings/general');
  await page.locator('#g-page').fill('20');
  await expect(page.locator('.navitem__mark')).toHaveCount(1);
  await page.locator('a.navitem[href="/settings/account"]').click();
  await page.getByRole('button', { name: '退出登录' }).click();
  await expect(page.locator('#l-user')).toBeVisible();
  await page.locator('#l-user').fill(USER);
  await page.locator('#l-pass').fill(PASSWORD);
  await page.getByRole('button', { name: '登录' }).click();
  await expect(page.locator('#a-cur')).toBeVisible();
  // what was typed and not saved does not wait for whoever signs in next
  await expect(page.locator('.navitem__mark')).toHaveCount(0);
  await page.locator('a.navitem[href="/settings/general"]').click();
  await expect(page.locator('#g-page')).toHaveValue('50');
  await page.goto('/unread');
  await expect(page.locator('.reader')).toBeVisible();
});
