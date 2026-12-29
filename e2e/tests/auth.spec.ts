// Sign-in against a real token issuer. Skipped unless LONK_E2E_AUTH is set,
// because it needs the Compose stack from deploy/compose running:
//
//   cd deploy/compose && docker compose up -d
//   cd ../../e2e && LONK_E2E_AUTH=1 BASE_URL=http://localhost:8000 npx playwright test auth
//
// It creates its own user with add-user.sh and deletes it afterwards. The
// CLI test also needs a built `lonk` (cargo build -p lonk-cli), or LONK_BIN.
import { test, expect, type Page } from '@playwright/test';
import { execFileSync, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const COMPOSE = join(__dirname, '../../deploy/compose');
const LONK = process.env.LONK_BIN ?? join(__dirname, '../../target/debug/lonk');
const username = `e2e-${randomUUID().slice(0, 8)}`;
const password = `pw-${randomUUID()}`;
let temporaryPassword = '';

const script = (name: string, ...args: string[]) =>
  execFileSync(join(COMPOSE, name), args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });

test.describe.configure({ mode: 'serial' });
test.skip(!process.env.LONK_E2E_AUTH, 'set LONK_E2E_AUTH=1 with the Compose stack running');

test.beforeAll(() => {
  temporaryPassword = script('add-user.sh', username).trim();
});

test.afterAll(() => {
  try {
    script('rm-user.sh', username, '--delete');
  } catch {
    /* best effort */
  }
});

/** Get through Keycloak's pages, whichever of them it shows, back to `until`. */
async function throughKeycloak(page: Page, pass: string, until: () => Promise<boolean>) {
  for (let step = 0; step < 6 && !(await until()); step += 1) {
    await page.waitForLoadState('domcontentloaded');
    if (await page.locator('#username').isVisible()) {
      await page.fill('#username', username);
      await page.fill('#password', pass);
    } else if (await page.locator('#password-new').isVisible()) {
      // First sign-in: the temporary password has to be replaced.
      await page.fill('#password-new', password);
      await page.fill('#password-confirm', password);
    } else if (await page.locator('#email').isVisible()) {
      // First sign-in: Keycloak asks for the rest of the profile.
      await page.fill('#email', `${username}@example.com`);
      await page.fill('#firstName', 'E2E');
      await page.fill('#lastName', 'Tester');
    }
    await page.locator('#kc-login, input[type=submit], button[type=submit]').first().click();
    await page.waitForLoadState('domcontentloaded');
  }
}

test('sign in, create, list, delete, sign out', async ({ page, request, baseURL }) => {
  await page.goto('/');
  await expect(page.locator('#who')).toHaveText('Sign in to create links.');
  await expect(page.locator('#form button[type=submit]')).toBeDisabled();

  await page.click('#sign-in');
  const home = () => page.locator('#sign-out').isVisible();
  await throughKeycloak(page, temporaryPassword, home);
  await expect(page.locator('#who')).toHaveText(`Signed in as ${username}`);
  // The one-time code does not linger in the address bar.
  expect(new URL(page.url()).search).toBe('');
  await expect(page.locator('#no-links')).toBeVisible();

  await page.fill('#url', 'https://example.com/e2e/signed-in');
  await page.click('#form button[type=submit]');
  const short = page.locator('#short');
  await expect(short).toBeVisible();
  const href = (await short.getAttribute('href'))!;
  const hop = await request.get(href, { maxRedirects: 0 });
  expect(hop.status()).toBe(303);

  // The link shows up under "Your links", and survives a reload: the
  // session is restored without another trip to the issuer.
  const mine = page.locator('#links li');
  await expect(mine).toHaveCount(1);
  await expect(mine.first()).toContainText('https://example.com/e2e/signed-in');
  await page.reload();
  await expect(page.locator('#who')).toHaveText(`Signed in as ${username}`);
  await expect(mine).toHaveCount(1);

  // Anonymous callers still cannot create, or see what the user made.
  const anonymous = await request.post('/api/links', { data: { url: 'https://example.com/x' } });
  expect(anonymous.status()).toBe(401);
  expect((await request.get(`${href}/status`)).status()).toBe(401);

  // An access token about to run out is renewed with the refresh token,
  // without the user noticing.
  const expireToken = () =>
    page.evaluate(() => {
      const session = JSON.parse(sessionStorage.getItem('lonk.auth.session')!);
      sessionStorage.setItem('lonk.auth.session', JSON.stringify({ ...session, expires_at: 0 }));
      return session.access_token as string;
    });
  const stale = await expireToken();
  await page.reload();
  await expect(mine).toHaveCount(1);
  const renewed = await page.evaluate(
    () => JSON.parse(sessionStorage.getItem('lonk.auth.session')!).access_token,
  );
  expect(renewed).not.toBe(stale);

  await mine.first().getByRole('button', { name: /Delete/ }).click();
  await expect(mine).toHaveCount(0);
  expect((await request.get(href, { maxRedirects: 0 })).status()).toBe(404);

  await page.click('#sign-out');
  await expect(page.locator('#who')).toHaveText('Sign in to create links.');
  expect(page.url()).toBe(`${baseURL}/`);
  // Signed out at the issuer too: signing in asks for the password again.
  await page.click('#sign-in');
  await expect(page.locator('#username')).toBeVisible();
});

test('lonk login: confirm in the browser, then use the CLI', async ({ page, baseURL }) => {
  test.skip(!existsSync(LONK), `no lonk binary at ${LONK}`);
  const dir = mkdtempSync(join(tmpdir(), 'lonk-e2e-cli-'));
  const env = { ...process.env, LONK_CONFIG_DIR: dir };
  const lonk = (...args: string[]) =>
    execFileSync(LONK, args, { env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  try {
    lonk('setup', baseURL!);
    const login = spawn(LONK, ['login'], { env, stdio: ['ignore', 'ignore', 'pipe'] });
    let stderr = '';
    login.stderr.on('data', (chunk) => (stderr += chunk));
    const finished = new Promise<number | null>((resolve) => login.on('exit', resolve));

    await expect.poll(() => /https?:\/\/\S+user_code=\S+/.test(stderr)).toBe(true);
    await page.goto(stderr.match(/https?:\/\/\S+user_code=\S+/)![0]);
    // Sign in, then grant the device; Keycloak ends on a confirmation page.
    const granted = () => page.getByText(/Device Login Successful/i).isVisible();
    await throughKeycloak(page, password, granted);
    await expect(page.getByText(/Device Login Successful/i)).toBeVisible();

    expect(await finished, stderr).toBe(0);
    expect(stderr).toContain('logged in');

    const short = lonk('https://example.com/e2e/from-the-cli').trim();
    expect(short.startsWith(baseURL!)).toBe(true);
    expect(lonk('list')).toContain('https://example.com/e2e/from-the-cli');
    lonk('rm', short);
    expect(lonk('list')).toBe('');

    // Access tokens last five minutes; make the CLI renew now instead.
    const cache = join(dir, 'tokens', 'default.json');
    const expire = () => {
      const tokens = JSON.parse(readFileSync(cache, 'utf8'));
      writeFileSync(cache, JSON.stringify({ ...tokens, expires_at: 0 }));
      return tokens.access_token as string;
    };
    const stale = expire();
    expect(lonk('list')).toBe('');
    expect(JSON.parse(readFileSync(cache, 'utf8')).access_token).not.toBe(stale);

    // Cut the account off: the CLI's login ends with it.
    script('rm-user.sh', username);
    expire();
    let refused = '';
    try {
      lonk('list');
    } catch (err) {
      refused = String((err as { stderr?: string }).stderr);
    }
    expect(refused).toContain('has ended');
    expect(existsSync(cache)).toBe(false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
