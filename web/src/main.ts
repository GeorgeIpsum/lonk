import './style.css';
import {
  createClient,
  LonkError,
  type HeaderPair,
  type LinkDetail,
  type PointerCounts,
  type VisitCounts,
  type LinkResponse,
  type LinkSummary,
} from 'lonk-client';
import { SignedOutError, startAuth, type Auth } from './auth';

const $ = <T extends HTMLElement>(selector: string) => document.querySelector<T>(selector)!;

const form = $<HTMLFormElement>('#form');
const urlInput = $<HTMLInputElement>('#url');
const expires = $<HTMLSelectElement>('#expires');
const expiry = $('#expiry');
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
const intro = $('#intro');
const advanced = $('#advanced');
const mineTitle = $('#mine-title');
const scope = $('#scope');
const allLinks = $<HTMLInputElement>('#all-links');
const slugInput = $<HTMLInputElement>('#slug');
const activity = $('#activity');
const loadActivity = $<HTMLButtonElement>('#load-activity');
const activityList = $<HTMLUListElement>('#activity-list');
const lookup = $('#lookup');
const lookupForm = $<HTMLFormElement>('#lookup-form');
const lookupId = $<HTMLInputElement>('#lookup-id');
const lookupResult = $('#lookup-result');

// `auth` stays null on a server with auth off, where everything below
// behaves as it always has.
let auth: Auth | null = null;
let client = createClient();
// The signed-in person's lonk roles, as the server reports them. They only
// decide what the page shows; the server checks every request itself.
let roles: string[] = [];
// Whether the server lets this person choose a link's slug.
let customSlugs = false;
// The person's links against the most they may have, if the server limits it.
let quota: { used: number; max: number } | undefined;
const isAdmin = () => roles.includes('lonk-admin');
const isReader = () => roles.includes('lonk-reader');
const canCreate = () => isAdmin() || roles.includes('lonk-user');

function showError(err: unknown) {
  error.textContent = err instanceof Error ? err.message : 'Something went wrong.';
  error.hidden = false;
}

/** Reflect who is signed in, and what they may do, in the page. */
function renderAccount() {
  if (!auth) return;
  const user = auth.user();
  account.hidden = false;
  // Three views: someone who creates links (as before), an admin (who also
  // sees everyone's links and their metadata), and a reader (who can only
  // look a link up).
  const creator = user === null || canCreate();
  const label = isAdmin() ? ' (admin)' : !creator && isReader() ? ' (read-only)' : '';
  const room = quota ? `, ${quota.used} of ${quota.max} links used` : '';
  who.textContent = user ? `Signed in as ${user}${label}${room}` : 'Sign in to create links.';
  signIn.hidden = user !== null;
  signOut.hidden = user === null;
  submit.disabled = user === null;
  form.hidden = !creator;
  advanced.hidden = !creator;
  slugInput.hidden = !customSlugs;
  intro.textContent = creator
    ? 'Paste a long URL, get a short one — with a QR code.'
    : 'Look up where a short link goes.';
  if (!creator) result.hidden = true;
  mine.hidden = user === null || !canCreate();
  scope.hidden = !isAdmin();
  activity.hidden = user === null || !isAdmin();
  if (activity.hidden) activityList.replaceChildren();
  lookup.hidden = user === null || !(isAdmin() || isReader());
  if (lookup.hidden) lookupResult.hidden = true;
}

/** The session is gone (expired, revoked, or refused by the server). */
function sessionEnded(err: unknown): boolean {
  const ended = err instanceof SignedOutError || (err instanceof LonkError && err.status === 401);
  if (ended) {
    auth?.expire();
    roles = [];
    allLinks.checked = false;
    renderAccount();
  }
  return ended;
}

/** The server's UTC `YYYY-MM-DD HH:MM:SS` in the reader's own time zone. */
function localTime(utc: string): string {
  const date = new Date(`${utc.replace(' ', 'T')}Z`);
  return Number.isNaN(date.getTime()) ? `${utc} UTC` : date.toLocaleString();
}

function row(term: string, value: string | HTMLElement): HTMLElement[] {
  const dt = document.createElement('dt');
  dt.textContent = term;
  const dd = document.createElement('dd');
  dd.append(value);
  return [dt, dd];
}

/** Put a link that was just made in the result area, with its QR code. */
function showCreated(link: LinkResponse) {
  short.href = link.short_url;
  short.textContent = location.origin + link.short_url;
  qr.src = link.qr_url;
  expiry.hidden = !link.expires_at;
  if (link.expires_at) expiry.textContent = `Expires ${localTime(link.expires_at)}`;
  result.hidden = false;
}

/**
 * Admin only: make a new link that takes over from link `id`, with an
 * expiry chosen here (the same choices as the main form).
 */
function pointerControls(id: string, full?: string): HTMLElement {
  const box = document.createElement('span');
  box.className = 'pointer';
  if (full) {
    box.textContent = full;
    return box;
  }
  const lifetime = expires.cloneNode(true) as HTMLSelectElement;
  lifetime.removeAttribute('id');
  lifetime.value = '';
  lifetime.setAttribute('aria-label', 'Pointer expiry');
  const create = document.createElement('button');
  create.type = 'button';
  create.textContent = 'Create pointer';
  create.addEventListener('click', async () => {
    error.hidden = true;
    create.disabled = true;
    try {
      const seconds = Number(lifetime.value);
      const link = await client.createPointer(id, seconds > 0 ? { expires_in: seconds } : {});
      // Shown where a newly created link always is; the list is redrawn.
      showCreated(link);
      result.scrollIntoView({ block: 'nearest' });
      void refreshLinks();
    } catch (err) {
      if (!sessionEnded(err)) showError(err);
    } finally {
      create.disabled = false;
    }
  });
  box.append(lifetime, create);
  return box;
}

/** "1 live of 3, 2 made of 10": what a link's pointer limits leave. */
function pointerUsage(detail: LinkDetail, used: PointerCounts): string {
  const of = (max?: number) => (max === undefined ? ' (no limit)' : ` of ${max}`);
  return (
    `${used.live} live${of(detail.max_live_pointers)}, ` +
    `${used.total} made${of(detail.max_total_pointers)}`
  );
}

/** Why no further pointer can be made, if that is so. The server decides; this saves a refusal. */
function limitReached(detail: LinkDetail, used?: PointerCounts): string | undefined {
  if (!used) return undefined;
  if (detail.max_total_pointers !== undefined && used.total >= detail.max_total_pointers) {
    return 'None: every pointer this link allows has been made';
  }
  if (detail.max_live_pointers !== undefined && used.live >= detail.max_live_pointers) {
    return 'None until a live pointer expires or is deleted';
  }
  return undefined;
}

/**
 * One link, in full. Metadata is shown to admins only, and always as text:
 * it is whatever the link's creator stored.
 */
function visitText(visits: VisitCounts): string {
  if (visits.count === 0 && !visits.family) return 'None yet';
  let text = String(visits.count);
  if (visits.last) text += `, last ${localTime(visits.last)}`;
  if (visits.family !== undefined && visits.family !== visits.count) {
    text += ` (${visits.family} with its pointers)`;
  }
  return text;
}

function renderDetail(detail: LinkDetail): HTMLElement {
  const list = document.createElement('dl');
  list.className = 'detail';
  const anchor = document.createElement('a');
  anchor.href = client.shortUrl(detail.id);
  anchor.textContent = location.origin + client.shortUrl(detail.id);
  list.append(...row('Short link', anchor), ...row('Destination', detail.url));
  list.append(...row('Created', localTime(detail.created_at)));
  if (detail.expires_at) {
    const when = localTime(detail.expires_at);
    list.append(...row('Expiry', detail.expired ? `Expired ${when}` : `Expires ${when}`));
  }
  if (detail.owner_client) list.append(...row('Created by', detail.owner_client));
  if (detail.disabled) list.append(...row('State', 'Disabled: does not redirect'));
  if (detail.visits) list.append(...row('Visits', visitText(detail.visits)));
  if (detail.ref) list.append(...row('Adds to destination', `?${detail.ref}=${detail.id}`));
  for (const [name, value] of detail.headers ?? []) {
    list.append(...row('Response header', `${name}: ${value}`));
  }
  if (detail.points_to) list.append(...row('Pointer to', detail.points_to));
  if (isAdmin()) {
    list.append(...row('Allows pointers', detail.pointable ? 'Yes' : 'No'));
    if (detail.pointable) {
      const used = detail.pointers;
      if (used) list.append(...row('Pointers', pointerUsage(detail, used)));
      list.append(...row('New pointer', pointerControls(detail.id, limitReached(detail, used))));
    }
    if (detail.metadata === undefined) {
      list.append(...row('Metadata', 'None'));
    } else {
      const pre = document.createElement('pre');
      pre.className = 'metadata';
      pre.textContent = JSON.stringify(detail.metadata, null, 2);
      list.append(...row('Metadata', pre));
    }
  }
  return list;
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
      item.append(anchor, target);
      if (link.visits) {
        const visits = document.createElement('span');
        visits.className = 'visits';
        visits.textContent = link.visits.count === 1 ? '1 visit' : `${link.visits.count} visits`;
        item.append(visits);
      }
      if (link.expires_at) {
        const when = document.createElement('span');
        when.className = 'expiry';
        when.textContent = link.expired
          ? 'Expired'
          : `Expires ${localTime(link.expires_at)}`;
        item.classList.toggle('expired', link.expired === true);
        item.append(when);
      }
      if (allLinks.checked) {
        const owner = document.createElement('span');
        owner.className = 'owner';
        owner.textContent = link.owner_client ?? 'no owner';
        item.append(owner);
      }
      if (isAdmin()) {
        const details = document.createElement('button');
        details.type = 'button';
        details.textContent = 'Details';
        details.setAttribute('aria-label', `Details of ${anchor.textContent}`);
        details.addEventListener('click', async () => {
          const open = item.querySelector('.detail');
          if (open) {
            open.remove();
            return;
          }
          details.disabled = true;
          try {
            item.append(renderDetail(await client.getLink(link.id)));
          } catch (err) {
            if (!sessionEnded(err)) showError(err);
          } finally {
            details.disabled = false;
          }
        });
        item.append(details);
      }
      const toggle = document.createElement('button');
      toggle.type = 'button';
      toggle.textContent = link.disabled ? 'Enable' : 'Disable';
      toggle.setAttribute('aria-label', `${toggle.textContent} ${anchor.textContent}`);
      toggle.addEventListener('click', async () => {
        error.hidden = true;
        toggle.disabled = true;
        try {
          await (link.disabled ? client.enableLink(link.id) : client.disableLink(link.id));
          await refreshLinks();
        } catch (err) {
          toggle.disabled = false;
          if (!sessionEnded(err)) showError(err);
        }
      });
      if (link.disabled) {
        const off = document.createElement('span');
        off.className = 'off';
        off.textContent = 'Disabled';
        item.classList.add('disabled');
        item.append(off);
      }
      item.append(toggle, remove);
      return item;
    }),
  );
}

async function refreshLinks() {
  if (!auth?.user() || !canCreate()) return;
  const everyone = isAdmin() && allLinks.checked;
  mineTitle.textContent = everyone ? "Everyone's links" : 'Your links';
  noLinks.textContent = everyone
    ? 'Nobody has created any links yet.'
    : 'You have not created any links yet.';
  try {
    renderLinks(await client.listLinks(everyone ? { all: true } : {}));
    // The list is redrawn after every create and delete, which is exactly
    // when the number of links used changes.
    if (quota) {
      quota = (await client.whoami()).quota;
      renderAccount();
    }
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
    const expiresIn = Number(expires.value);
    const link = await client.createLink({
      url: urlInput.value,
      headers: collectHeaders(),
      ...(expiresIn > 0 ? { expires_in: expiresIn } : {}),
      ...(customSlugs && slugInput.value ? { slug: slugInput.value } : {}),
    });
    showCreated(link);
    slugInput.value = '';
    // An older server ignores the request and makes a permanent link.
    if (expiresIn > 0 && !link.expires_at) {
      expiry.hidden = false;
      expiry.textContent = 'This server does not support expiry: the link will not expire.';
    }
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

allLinks.addEventListener('change', () => {
  error.hidden = true;
  void refreshLinks();
});

/** A bare slug, or the last path segment of a pasted short link. */
function slugOf(input: string): string {
  const text = input.trim();
  try {
    const segments = new URL(text).pathname.split('/').filter(Boolean);
    return segments[segments.length - 1] ?? '';
  } catch {
    return text;
  }
}

lookupForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  error.hidden = true;
  lookupResult.hidden = true;
  const slug = slugOf(lookupId.value);
  try {
    lookupResult.replaceChildren(renderDetail(await client.getLink(slug)));
  } catch (err) {
    if (sessionEnded(err)) return;
    if (!(err instanceof LonkError && err.status === 404)) {
      showError(err);
      return;
    }
    const none = document.createElement('p');
    none.className = 'hint';
    // The server answers the same for a link that is not yours to see.
    none.textContent = `No such link: ${slug}`;
    lookupResult.replaceChildren(none);
  }
  lookupResult.hidden = false;
});

const ACTIONS: Record<string, string> = {
  'link.create': 'created',
  'link.delete': 'deleted',
  'link.disable': 'disabled',
  'link.enable': 'enabled',
  'pointer.create': 'created the pointer',
  'link.purge': 'purged expired links',
  'links.export': 'exported the links',
  'links.import': 'imported links',
};

// The audit log, for admins: the 50 most recent changes.
loadActivity.addEventListener('click', async () => {
  error.hidden = true;
  loadActivity.disabled = true;
  try {
    const entries = await client.auditLog({ limit: 50 });
    activityList.replaceChildren(
      ...entries.map((entry) => {
        const item = document.createElement('li');
        const what = ACTIONS[entry.action] ?? entry.action;
        let text = `${localTime(entry.at)}: ${entry.actor_client} ${what} ${entry.link_id ?? ''}`;
        if (typeof entry.detail?.points_to === 'string') text += ` to ${entry.detail.points_to}`;
        if (entry.detail && 'owner' in entry.detail) text += " (someone else's link)";
        item.textContent = text;
        return item;
      }),
    );
    if (entries.length === 0) {
      const none = document.createElement('li');
      none.textContent = 'Nothing has been recorded yet.';
      activityList.append(none);
    }
  } catch (err) {
    if (!sessionEnded(err)) showError(err);
  } finally {
    loadActivity.disabled = false;
  }
});

/** Ask the server which roles the signed-in person holds. */
async function loadRoles() {
  roles = [];
  customSlugs = false;
  quota = undefined;
  if (!auth?.user()) return;
  try {
    const me = await client.whoami();
    roles = me.roles;
    customSlugs = me.custom_slugs === true;
    quota = me.quota;
  } catch (err) {
    if (sessionEnded(err)) return;
    // A server from before roles were reported: everyone signed in creates.
    if (err instanceof LonkError && err.status === 404) roles = ['lonk-user'];
    else showError(err);
  }
}

signIn.addEventListener('click', () => {
  error.hidden = true;
  auth?.signIn().catch(showError);
});
signOut.addEventListener('click', () => {
  auth?.signOut().catch(showError);
});

async function start() {
  const meta = await client.authMetadata().catch(() => null);
  if (!meta) {
    // Auth off: nobody to ask about, so ask what anyone may do.
    customSlugs = (await client.features().catch(() => ({}) as { custom_slugs?: boolean }))
      .custom_slugs === true;
    slugInput.hidden = !customSlugs;
    return;
  }
  try {
    auth = await startAuth(meta);
  } catch (err) {
    // A sign-in that failed on the way back: say why, then offer it again.
    showError(err);
    auth = await startAuth(meta);
  }
  const { headers } = auth;
  client = createClient('', { auth: headers });
  await loadRoles();
  renderAccount();
  await refreshLinks();
}

start().catch(showError);
