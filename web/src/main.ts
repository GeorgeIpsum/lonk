import './style.css';
import { createClient, LonkError, type HeaderPair, type LinkSummary } from 'lonk-client';
import { SignedOutError, startAuth, type Auth } from './auth';

const $ = <T extends HTMLElement>(selector: string) => document.querySelector<T>(selector)!;

const form = $<HTMLFormElement>('#form');
const urlInput = $<HTMLInputElement>('#url');
const submit = $<HTMLButtonElement>('#form button[type=submit]');
const error = $<HTMLParagraphElement>('#error');
const result = $('#result');
const short = $<HTMLAnchorElement>('#short');
const qr = $<HTMLImageElement>('#qr');
const headersBox = $<HTMLDivElement>('#headers');
const account = $('#account');
const who = $('#who');
const signIn = $<HTMLButtonElement>('#sign-in');
const signOut = $<HTMLButtonElement>('#sign-out');
const mine = $('#mine');
const links = $<HTMLUListElement>('#links');
const noLinks = $('#no-links');

// `auth` stays null on a server with auth off, where everything below
// behaves as it always has.
let auth: Auth | null = null;
let client = createClient();

function showError(err: unknown) {
  error.textContent = err instanceof Error ? err.message : 'Something went wrong.';
  error.hidden = false;
}

/** Reflect who is signed in, and what they may do, in the page. */
function renderAccount() {
  if (!auth) return;
  const user = auth.user();
  account.hidden = false;
  who.textContent = user ? `Signed in as ${user}` : 'Sign in to create links.';
  signIn.hidden = user !== null;
  signOut.hidden = user === null;
  submit.disabled = user === null;
  mine.hidden = user === null;
}

/** The session is gone (expired, revoked, or refused by the server). */
function sessionEnded(err: unknown): boolean {
  const ended = err instanceof SignedOutError || (err instanceof LonkError && err.status === 401);
  if (ended) {
    auth?.expire();
    renderAccount();
  }
  return ended;
}

function renderLinks(list: LinkSummary[]) {
  noLinks.hidden = list.length > 0;
  links.replaceChildren(
    ...list.map((link) => {
      const item = document.createElement('li');
      const anchor = document.createElement('a');
      anchor.href = client.shortUrl(link.id);
      anchor.textContent = location.origin + client.shortUrl(link.id);
      const target = document.createElement('span');
      target.className = 'target';
      target.textContent = link.url;
      const remove = document.createElement('button');
      remove.type = 'button';
      remove.textContent = 'Delete';
      remove.setAttribute('aria-label', `Delete ${anchor.textContent}`);
      remove.addEventListener('click', async () => {
        remove.disabled = true;
        try {
          await client.deleteLink(link.id);
          await refreshLinks();
        } catch (err) {
          remove.disabled = false;
          if (!sessionEnded(err)) showError(err);
        }
      });
      item.append(anchor, target, remove);
      return item;
    }),
  );
}

async function refreshLinks() {
  if (!auth?.user()) return;
  try {
    renderLinks(await client.listLinks());
  } catch (err) {
    if (!sessionEnded(err)) showError(err);
  }
}

$<HTMLButtonElement>('#add-header').addEventListener('click', () => {
  const row = document.createElement('div');
  row.className = 'header-row';
  row.innerHTML =
    '<input class="h-name" placeholder="Header-Name">' +
    '<input class="h-value" placeholder="value">';
  headersBox.appendChild(row);
});

function collectHeaders(): HeaderPair[] {
  return [...headersBox.querySelectorAll<HTMLDivElement>('.header-row')]
    .map((row): HeaderPair => [
      row.querySelector<HTMLInputElement>('.h-name')!.value.trim(),
      row.querySelector<HTMLInputElement>('.h-value')!.value.trim(),
    ])
    .filter(([name]) => name !== '');
}

form.addEventListener('submit', async (e) => {
  e.preventDefault();
  error.hidden = true;
  result.hidden = true;
  try {
    const link = await client.createLink({ url: urlInput.value, headers: collectHeaders() });
    short.href = link.short_url;
    short.textContent = location.origin + link.short_url;
    qr.src = link.qr_url;
    result.hidden = false;
    void refreshLinks();
  } catch (err) {
    sessionEnded(err);
    showError(err);
  }
});

$<HTMLButtonElement>('#copy').addEventListener('click', () => {
  navigator.clipboard.writeText(short.textContent ?? '');
});

signIn.addEventListener('click', () => {
  error.hidden = true;
  auth?.signIn().catch(showError);
});
signOut.addEventListener('click', () => {
  auth?.signOut().catch(showError);
});

async function start() {
  const meta = await client.authMetadata().catch(() => null);
  if (!meta) return;
  try {
    auth = await startAuth(meta);
  } catch (err) {
    // A sign-in that failed on the way back: say why, then offer it again.
    showError(err);
    auth = await startAuth(meta);
  }
  const { headers } = auth;
  client = createClient('', { auth: headers });
  renderAccount();
  await refreshLinks();
}

start().catch(showError);
