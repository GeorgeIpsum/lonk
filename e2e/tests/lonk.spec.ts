import { test, expect } from '@playwright/test';

const SLUG = /[A-Za-z0-9]{7}$/;

test('create a short link through the form and follow it', async ({ page, request, baseURL }) => {
  await page.goto('/');
  await page.fill('#url', 'https://example.com/e2e/target');
  await page.click('button[type=submit]');

  const link = page.locator('#short');
  await expect(link).toBeVisible();
  await expect(link).toHaveText(new RegExp(`^${baseURL}/[A-Za-z0-9]{7}$`));

  const href = await link.getAttribute('href');
  expect(href).toMatch(SLUG);
  const res = await request.get(href!, { maxRedirects: 0 });
  expect(res.status()).toBe(303);
  expect(res.headers()['location']).toBe('https://example.com/e2e/target');
});

test('QR code renders for a created link', async ({ page, request }) => {
  await page.goto('/');
  await page.fill('#url', 'https://example.com/e2e/qr');
  await page.click('button[type=submit]');

  const qr = page.locator('#qr');
  await expect(qr).toBeVisible();
  const src = await qr.getAttribute('src');
  expect(src).toMatch(/\/qr$/);
  const res = await request.get(src!);
  expect(res.status()).toBe(200);
  expect(res.headers()['content-type']).toContain('image/svg+xml');
  expect(await res.text()).toContain('<svg');
});

test('rejected URL shows the error message in the UI', async ({ page }) => {
  await page.goto('/');
  // passes the browser's type=url check but fails the server's scheme rule
  await page.fill('#url', 'ftp://example.com/file');
  await page.click('button[type=submit]');

  const error = page.locator('#error');
  await expect(error).toBeVisible();
  await expect(error).toContainText('scheme');
});

test('unknown slug returns a JSON 404', async ({ request }) => {
  const res = await request.get('/zzzzzzz', { maxRedirects: 0 });
  expect(res.status()).toBe(404);
  const body = await res.json();
  expect(body.error).toBeTruthy();
});

test('POST /api/valid contract', async ({ request }) => {
  const good = await request.post('/api/valid', { data: { url: 'https://ok.example/x' } });
  expect(good.status()).toBe(200);
  expect(await good.json()).toEqual({ valid: true });

  const bad = await request.post('/api/valid', { data: { url: 'not a url' } });
  expect(bad.status()).toBe(200);
  const body = await bad.json();
  expect(body.valid).toBe(false);
  expect(body.error).toBeTruthy();
});

test('custom response header set via the advanced section', async ({ page, request }) => {
  await page.goto('/');
  await page.click('#advanced summary');
  await page.click('#add-header');
  await page.fill('.h-name', 'X-E2E-Header');
  await page.fill('.h-value', 'hello');
  await page.fill('#url', 'https://example.com/e2e/headers');
  await page.click('button[type=submit]');

  const link = page.locator('#short');
  await expect(link).toBeVisible();
  const href = await link.getAttribute('href');
  const res = await request.get(href!, { maxRedirects: 0 });
  expect(res.status()).toBe(303);
  expect(res.headers()['x-e2e-header']).toBe('hello');
});

test('link status reports alive and dead destinations', async ({ request, baseURL }) => {
  const alive = await request.post('/api/links', { data: { url: `${baseURL}/` } });
  const aliveId = (await alive.json()).id;
  const res1 = await request.get(`/${aliveId}/status`);
  expect(res1.status()).toBe(200);
  const body1 = await res1.json();
  expect(body1.alive).toBe(true);
  expect(body1.http_status).toBe(200);

  const dead = await request.post('/api/links', { data: { url: `${baseURL}/zzzzzzz` } });
  const deadId = (await dead.json()).id;
  const body2 = await (await request.get(`/${deadId}/status`)).json();
  expect(body2.alive).toBe(false);
  expect(body2.http_status).toBe(404);

  const missing = await request.get('/zzzzzzz/status');
  expect(missing.status()).toBe(404);
});

test('a link can be given an expiry in the form', async ({ page, request }) => {
  await page.goto('/');
  await expect(page.locator('#expires')).toHaveValue('');
  await page.fill('#url', 'https://example.com/e2e/expiring');
  await page.selectOption('#expires', '3600');
  const created = page.waitForResponse((res) => res.url().endsWith('/api/links'));
  await page.click('button[type=submit]');
  const body = await (await created).json();
  expect(body.expires_at).toMatch(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/);
  // About an hour from now, by the server's clock.
  const left = Date.parse(`${body.expires_at.replace(' ', 'T')}Z`) - Date.now();
  expect(Math.abs(left - 3_600_000)).toBeLessThan(60_000);

  await expect(page.locator('#expiry')).toContainText('Expires');
  const href = await page.locator('#short').getAttribute('href');
  expect((await request.get(href!, { maxRedirects: 0 })).status()).toBe(303);

  // The default leaves links permanent, and says nothing about expiry.
  await page.selectOption('#expires', '');
  await page.fill('#url', 'https://example.com/e2e/permanent');
  const again = page.waitForResponse((res) => res.url().endsWith('/api/links'));
  await page.click('button[type=submit]');
  expect((await (await again).json()).expires_at).toBeUndefined();
  await expect(page.locator('#expiry')).toBeHidden();
});
