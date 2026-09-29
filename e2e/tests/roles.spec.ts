// What the web UI shows to an admin and to a read-only person. Skipped
// unless LONK_E2E_AUTH is set; see auth.spec.ts for how to run it. Needs a
// built `lonk` (cargo build -p lonk-cli) or LONK_BIN, because the web UI
// cannot create a link with metadata: the CLI does that here.
import { test, expect, type Page } from '@playwright/test';
import { execFileSync, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const COMPOSE = join(__dirname, '../../deploy/compose');
const LONK = process.env.LONK_BIN ?? join(__dirname, '../../target/debug/lonk');
const tag = randomUUID().slice(0, 8);
const admin = { name: `e2e-admin-${tag}`, temporary: '', password: `pw-${randomUUID()}` };
const reader = { name: `e2e-reader-${tag}`, temporary: '', password: `pw-${randomUUID()}` };
type Person = typeof admin;

const script = (name: string, ...args: string[]) =>
  execFileSync(join(COMPOSE, name), args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });

const cliDir = mkdtempSync(join(tmpdir(), 'lonk-e2e-roles-'));
const env = { ...process.env, LONK_CONFIG_DIR: cliDir };
const lonk = (...args: string[]) =>
  execFileSync(LONK, args, { env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
// Set by the admin test, read by the reader test.
let slug = '';
let short = '';

test.describe.configure({ mode: 'serial' });
test.skip(!process.env.LONK_E2E_AUTH, 'set LONK_E2E_AUTH=1 with the Compose stack running');
test.skip(!existsSync(LONK), `no lonk binary at ${LONK}`);

test.beforeAll(() => {
  admin.temporary = script('add-user.sh', admin.name, '--admin').trim();
  reader.temporary = script('add-user.sh', reader.name, '--reader').trim();
});

test.afterAll(() => {
  try {
    if (short) lonk('rm', short);
  } catch {
    /* best effort */
  }
  for (const person of [admin, reader]) {
    try {
      script('rm-user.sh', person.name, '--delete');
    } catch {
      /* best effort */
    }
  }
  rmSync(cliDir, { recursive: true, force: true });
});

/** Get through Keycloak's pages, whichever of them it shows, back to `until`. */
async function throughKeycloak(page: Page, person: Person, until: () => Promise<boolean>) {
  const deadline = Date.now() + 20_000;
  while (!(await until()) && Date.now() < deadline) {
    await page.waitForLoadState('domcontentloaded');
    // Back on lonk's own page, which is still finding out who signed in:
    // there is nothing of Keycloak's to fill in or click.
    if (!page.url().includes('/realms/')) {
      await page.waitForTimeout(100);
      continue;
    }
    if (await page.locator('#username').isVisible()) {
      await page.fill('#username', person.name);
      await page.fill('#password', person.temporary);
    } else if (await page.locator('#password-new').isVisible()) {
      await page.fill('#password-new', person.password);
      await page.fill('#password-confirm', person.password);
    } else if (await page.locator('#email').isVisible()) {
      await page.fill('#email', `${person.name}@example.com`);
      await page.fill('#firstName', 'E2E');
      await page.fill('#lastName', 'Tester');
    }
    await page.locator('#kc-login, input[type=submit], button[type=submit]').first().click();
    await page.waitForLoadState('domcontentloaded');
  }
}

async function signIn(page: Page, person: Person) {
  await page.goto('/');
  await page.click('#sign-in');
  await throughKeycloak(page, person, () => page.locator('#sign-out').isVisible());
  await expect(page.locator('#who')).toContainText(`Signed in as ${person.name}`);
}

test('an admin sees everyone\'s links and their metadata', async ({ page, baseURL }) => {
  await signIn(page, admin);
  await expect(page.locator('#who')).toHaveText(`Signed in as ${admin.name} (admin)`);
  await expect(page.locator('#form')).toBeVisible();
  await expect(page.locator('#lookup')).toBeVisible();
  await expect(page.locator('#scope')).toBeVisible();

  // Log the CLI in as the same person (already signed in at the issuer),
  // and make a link with metadata and a ref parameter.
  lonk('setup', baseURL!);
  const login = spawn(LONK, ['login'], { env, stdio: ['ignore', 'ignore', 'pipe'] });
  let stderr = '';
  login.stderr.on('data', (chunk) => (stderr += chunk));
  const finished = new Promise<number | null>((resolve) => login.on('exit', resolve));
  await expect.poll(() => /https?:\/\/\S+user_code=\S+/.test(stderr)).toBe(true);
  const granted = () => page.getByText(/Device Login Successful/i).isVisible();
  await page.goto(stderr.match(/https?:\/\/\S+user_code=\S+/)![0]);
  await throughKeycloak(page, admin, granted);
  expect(await finished, stderr).toBe(0);
  short = lonk(
    '--metadata',
    '{"order": 7, "note": "<img src=x onerror=alert(1)>"}',
    '--ref',
    '--max-live-pointers',
    '1',
    'https://example.com/e2e/roles',
  ).trim();
  slug = short.split('/').pop()!;

  await page.goto('/');
  const mine = page.locator('#links li');
  await expect(mine).toHaveCount(1);
  // Metadata is not in the list; it is fetched when asked for.
  await expect(mine.first()).not.toContainText('order');
  await mine.first().getByRole('button', { name: /Details/ }).click();
  const metadata = mine.first().locator('.metadata');
  await expect(metadata).toContainText('"order": 7');
  // Shown as text, never as markup.
  await expect(metadata).toContainText('<img src=x onerror=alert(1)>');
  await expect(mine.first().locator('.metadata img')).toHaveCount(0);
  await expect(mine.first().locator('.detail')).toContainText(`?lonk=${slug}`);

  // The link allows pointers, one live at a time, so the admin can make
  // one from here: a new short link to the same place.
  await expect(mine.first().locator('.detail')).toContainText('0 live of 1, 0 made (no limit)');
  await mine.first().getByRole('button', { name: 'Create pointer' }).click();
  const pointer = page.locator('#short');
  await expect(pointer).toContainText(baseURL!);
  const pointerHref = (await pointer.getAttribute('href'))!;
  const pointerSlug = pointerHref.split('/').pop()!;
  expect(pointerSlug).not.toBe(slug);
  const hop = await page.request.get(pointerHref, { maxRedirects: 0 });
  expect(hop.status()).toBe(303);
  expect(hop.headers().location).toBe(`https://example.com/e2e/roles?lonk=${pointerSlug}`);
  await expect(page.locator('#links li')).toHaveCount(2);
  const newest = page.locator('#links li').first();
  await newest.getByRole('button', { name: /Details/ }).click();
  await expect(newest.locator('.detail')).toContainText(`Pointer to${slug}`);
  await expect(newest.locator('.metadata')).toContainText('"order": 7');
  // The one live pointer is this one: no more until it goes.
  await expect(newest.locator('.detail')).toContainText('1 live of 1, 1 made (no limit)');
  await expect(newest.locator('.detail')).toContainText('None until a live pointer expires');
  await expect(newest.getByRole('button', { name: 'Create pointer' })).toHaveCount(0);
  await newest.getByRole('button', { name: /^Delete/ }).click();
  await expect(page.locator('#links li')).toHaveCount(1);

  // Everyone's links, with who made them.
  await page.check('#all-links');
  await expect(page.locator('#mine-title')).toHaveText("Everyone's links");
  await expect(page.locator('#links li', { hasText: 'e2e/roles' }).locator('.owner')).toHaveText('lonk-cli');

  // Looking a link up by its short URL shows the same, metadata included.
  await page.fill('#lookup-id', short);
  await page.click('#lookup-form button');
  await expect(page.locator('#lookup-result')).toContainText('https://example.com/e2e/roles');
  await expect(page.locator('#lookup-result .metadata')).toContainText('"order": 7');
});

test('a read-only person can look a link up and nothing else', async ({ page }) => {
  expect(slug).not.toBe('');
  await signIn(page, reader);
  await expect(page.locator('#who')).toHaveText(`Signed in as ${reader.name} (read-only)`);
  await expect(page.locator('#form')).toBeHidden();
  await expect(page.locator('#advanced')).toBeHidden();
  await expect(page.locator('#mine')).toBeHidden();
  await expect(page.locator('#error')).toBeHidden();
  await expect(page.locator('#lookup')).toBeVisible();

  await page.fill('#lookup-id', slug);
  await page.click('#lookup-form button');
  const found = page.locator('#lookup-result');
  await expect(found).toContainText('https://example.com/e2e/roles');
  await expect(found).toContainText(`?lonk=${slug}`);
  // The read-only view does not show metadata.
  await expect(found.locator('.metadata')).toHaveCount(0);
  await expect(found).not.toContainText('Metadata');
  await expect(found).not.toContainText('order');

  await page.fill('#lookup-id', 'nosuch1');
  await page.click('#lookup-form button');
  await expect(found).toHaveText('No such link: nosuch1');

  // The view survives a reload, and sign-out returns to the public page.
  await page.reload();
  await expect(page.locator('#form')).toBeHidden();
  await page.click('#sign-out');
  await expect(page.locator('#form')).toBeVisible();
  await expect(page.locator('#lookup')).toBeHidden();
});
