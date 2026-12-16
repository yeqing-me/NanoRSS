// Reading: subscribing, opening articles, the keyboard, and the layout at desktop and phone width.
import { expect, test } from '../fixtures.ts';

test('a feed is added by its address and its articles are listed', async ({ page, app }) => {
  await page.goto('/');
  await page.locator('.empty .btn--primary').click();
  await page.locator('#add-url').fill(app.origin.fixed('a'));
  await page.locator('#add-url').press('Enter');
  // one address found: the dialog shows it, with nothing to choose
  await expect(page.locator('dialog[open] .choice--only')).toHaveCount(1);
  await page.locator('dialog[open] .dialog__foot .btn--primary').click();
  await expect(page.locator('dialog[open]')).toHaveCount(0);
  await page.goto('/all');
  await expect(page.locator('.entry')).toHaveCount(12);
});

test('the add dialog picks a driver first and validates a GitHub repository below it', async ({ page }) => {
  await page.goto('/');
  await page.locator('.empty .btn--primary').click();
  const kind = page.getByRole('combobox', { name: '类型' });
  await expect(kind).toContainText('RSS/Atom');
  await expect(page.getByLabel('网址')).toBeVisible();
  await kind.click();
  await page.getByRole('option', { name: 'GitHub' }).click();
  const url = page.getByLabel('GitHub 仓库');
  await url.fill('octo/demo');
  await expect(page.locator('dialog[open]')).toContainText('octo/demo');
  await url.fill('not a repo');
  await expect(page.locator('dialog[open]')).not.toContainText('octo/demo');
  await page.locator('dialog[open] .dialog__foot .btn--primary').click();
  await expect(page.getByText('请输入 owner/repo 或 GitHub 仓库地址', { exact: true })).toBeVisible();
});

test('the add dialog offers NodeSeek RSS or web scraping with an optional Cookie', async ({ page }) => {
  await page.goto('/');
  await page.locator('.empty .btn--primary').click();
  await page.getByRole('combobox', { name: '类型' }).click();
  await page.getByRole('option', { name: 'NodeSeek' }).click();
  await expect(page.getByRole('radiogroup', { name: '抓取方式' })).toBeVisible();
  await expect(page.getByRole('radio', { name: 'RSS' })).toBeChecked();
  await expect(page.getByLabel('Cookie（可选）')).toHaveCount(0);
  await expect(page.getByLabel('文件夹')).toHaveCount(0);
  await expect(page.getByRole('button', { name: '网络设置' })).toBeVisible();
  await expect(page.getByRole('combobox', { name: '网络' })).toHaveCount(0);
  await page.getByRole('button', { name: '网络设置' }).click();
  await expect(page.getByRole('combobox', { name: '网络' })).toBeVisible();
  await page.getByText('网页抓取', { exact: true }).click();
  await expect(page.getByLabel('Cookie（可选）')).toBeVisible();
  await expect(page.getByLabel('Cookie（可选）')).toHaveAttribute('maxlength', '8192');
});

test('an article opens with its text; the bars stay outside what scrolls', async ({ page, app }) => {
  await app.subscribe('a');
  await page.goto('/all');
  await page.locator('.entry__link').first().click();
  await expect(page.locator('.article__title')).toHaveText('Local First Weekly 1');
  await expect(page.locator('.pane--article .prose')).toContainText('first paragraph');
  const source = page.locator('.article__meta a');
  await expect(source).toHaveText(/^http:\/\/127\.0\.0\.1:\d+\/fixed\/a\/\d+$/);
  await expect(source).toHaveAttribute('href', /\/fixed\/a\/\d+$/);
  const where = await page.evaluate(() => {
    const list = document.querySelector('.pane--list .pane__scroll')!;
    const article = document.querySelector('.pane--article .pane__scroll')!;
    article.scrollTop = 400;
    return {
      listBarScrolls: list.contains(document.querySelector('.listbar')),
      articleBarScrolls: article.contains(document.querySelector('.artbar')),
      articleScrolled: article.scrollTop > 0,
      barTop: Math.round(document.querySelector('.artbar')!.getBoundingClientRect().top),
      pageScrolls: document.documentElement.scrollHeight > window.innerHeight + 1,
    };
  });
  expect(where).toEqual({ listBarScrolls: false, articleBarScrolls: false, articleScrolled: true, barTop: 0, pageScrolls: false });
});

test('the keyboard reads: j opens the next article, s stars it, m marks it unread', async ({ page, app }) => {
  await app.subscribe('a');
  await page.goto('/all');
  await page.locator('.entry__link').first().click();
  await expect(page.locator('.article__title')).toHaveText('Local First Weekly 1');
  await page.locator('.entry__link').first().focus();
  await page.keyboard.press('j');
  await expect(page.locator('.article__title')).toHaveText('Local First Weekly 2');
  const star = page.locator('.artbar__acts [data-tip-key="s"]');
  await expect(star).toHaveAttribute('aria-pressed', 'false');
  await page.keyboard.press('s');
  await expect(star).toHaveAttribute('aria-pressed', 'true');
  const row = page.locator('.entry.is-selected');
  await expect(row).toHaveClass(/is-read/);
  await page.keyboard.press('m');
  await expect(row).not.toHaveClass(/is-read/);
});

test('at phone width an article scrolls between two bars and the page itself does not', async ({ page, app }) => {
  await app.subscribe('a');
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/all');
  await page.locator('.entry__link').first().click();
  await expect(page.locator('.article__title')).toBeVisible();
  const where = await page.evaluate(() => {
    const scroller = document.querySelector('.pane--article .pane__scroll')!;
    scroller.scrollTop = 300;
    return {
      list: getComputedStyle(document.querySelector('.pane--list')!).display,
      scrolled: scroller.scrollTop > 0,
      barTop: Math.round(document.querySelector('.artbar')!.getBoundingClientRect().top),
      actionsFromBottom: Math.round(window.innerHeight - document.querySelector('.mobile-actions')!.getBoundingClientRect().bottom),
      pageWider: document.documentElement.scrollWidth > window.innerWidth,
      pageScrolls: document.documentElement.scrollHeight > window.innerHeight + 1,
    };
  });
  expect(where).toEqual({ list: 'none', scrolled: true, barTop: 0, actionsFromBottom: 0, pageWider: false, pageScrolls: false });
});
