#!/usr/bin/env node
// End-to-end check of the compose stack: registers a throwaway machine client,
// gets a DPoP-bound token from Keycloak, and exercises lonkd's API with it.
//
//   docker compose up -d --build && node smoke-test.mjs
//
// Needs Node 20+ and nothing else. Reads KEYCLOAK_URL and LONK_PUBLIC_URL
// (same defaults as compose.yml). Exits non-zero on the first failed check.
import { execFileSync } from 'node:child_process';
import { createHash, randomUUID, webcrypto as crypto } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const KEYCLOAK = (process.env.KEYCLOAK_URL ?? 'http://localhost:8080').replace(/\/+$/, '');
const LONK = (process.env.LONK_PUBLIC_URL ?? 'http://localhost:8000').replace(/\/+$/, '');
const ISSUER = `${KEYCLOAK}/realms/lonk`;
const TOKEN_URL = `${ISSUER}/protocol/openid-connect/token`;

const b64u = (bytes) => Buffer.from(bytes).toString('base64url');
const now = () => Math.floor(Date.now() / 1000);
let passed = 0;

function check(what, ok, detail = '') {
  if (!ok) {
    console.error(`FAIL  ${what}${detail ? `: ${detail}` : ''}`);
    process.exitCode = 1;
    throw new Error('smoke test failed');
  }
  passed += 1;
  console.log(`ok    ${what}`);
}

async function newKey(kid) {
  const pair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign']);
  const { kty, crv, x, y } = await crypto.subtle.exportKey('jwk', pair.publicKey);
  const jkt = createHash('sha256').update(JSON.stringify({ crv, kty, x, y })).digest('base64url');
  return { privateKey: pair.privateKey, jwk: { kty, crv, x, y }, jkt, kid };
}

async function sign(key, header, payload) {
  const input = `${b64u(JSON.stringify(header))}.${b64u(JSON.stringify(payload))}`;
  const sig = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, key.privateKey, Buffer.from(input));
  return `${input}.${b64u(sig)}`;
}

function proof(key, method, url, accessToken) {
  const claims = { htm: method, htu: url.split('?')[0], iat: now(), jti: randomUUID() };
  if (accessToken) claims.ath = createHash('sha256').update(accessToken).digest('base64url');
  return sign(key, { typ: 'dpop+jwt', alg: 'ES256', jwk: key.jwk }, claims);
}

/** client_credentials with a signed-JWT client assertion and a DPoP proof. */
async function getToken(clientId, key) {
  const assertion = await sign(key, { alg: 'ES256', typ: 'JWT', kid: key.kid }, {
    iss: clientId, sub: clientId, aud: ISSUER, jti: randomUUID(), iat: now(), exp: now() + 60,
  });
  const res = await fetch(TOKEN_URL, {
    method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded', DPoP: await proof(key, 'POST', TOKEN_URL) },
    body: new URLSearchParams({
      grant_type: 'client_credentials',
      client_assertion_type: 'urn:ietf:params:oauth:client-assertion-type:jwt-bearer',
      client_assertion: assertion,
    }),
  });
  return { status: res.status, body: await res.json() };
}

/** A lonkd request authenticated as `key` holding `token`. */
async function api(key, token, method, path, body) {
  const url = `${LONK}${path}`;
  return fetch(url, {
    method,
    redirect: 'manual',
    headers: {
      Authorization: `DPoP ${token}`,
      DPoP: await proof(key, method, url, token),
      ...(body ? { 'Content-Type': 'application/json' } : {}),
    },
    body: body && JSON.stringify(body),
  });
}

function script(name, ...args) {
  return execFileSync(join(HERE, name), args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
}

const suffix = randomUUID().slice(0, 8);
const machine = `smoke-${suffix}`;
const other = `smoke-other-${suffix}`;
const tmp = mkdtempSync(join(tmpdir(), 'lonk-smoke-'));
const registered = [];

try {
  // --- discovery -----------------------------------------------------------
  let res = await fetch(`${LONK}/.well-known/oauth-protected-resource`);
  check('lonkd publishes resource metadata', res.status === 200, `status ${res.status}`);
  const meta = await res.json();
  check('metadata names this Keycloak realm as the issuer', meta.authorization_servers?.[0] === ISSUER,
    JSON.stringify(meta.authorization_servers));

  res = await fetch(`${LONK}/api/links`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{"url":"https://example.com/"}',
  });
  check('anonymous link creation is refused', res.status === 401, `status ${res.status}`);
  check('the refusal carries a DPoP challenge', (res.headers.get('www-authenticate') ?? '').startsWith('DPoP '));

  // --- registration --------------------------------------------------------
  const key = await newKey('smoke-key');
  const keyFile = join(tmp, 'machine.jwk.json');
  writeFileSync(keyFile, JSON.stringify({ ...key.jwk, kid: key.kid, use: 'sig', alg: 'ES256' }));
  script('add-machine.sh', machine, keyFile);
  registered.push(machine);
  check('add-machine.sh registers a machine client', true);

  const privateFile = join(tmp, 'private.jwk.json');
  writeFileSync(privateFile, JSON.stringify({ ...key.jwk, d: 'bm90LWEtcmVhbC1rZXk' }));
  let refused = false;
  try { script('add-machine.sh', `${machine}-x`, privateFile); } catch { refused = true; }
  check('add-machine.sh refuses a file containing a private key', refused);

  // --- token ---------------------------------------------------------------
  let tok = await getToken(machine, key);
  check('Keycloak issues a token to the machine', tok.status === 200, JSON.stringify(tok.body));
  const token = tok.body.access_token;
  const claims = JSON.parse(Buffer.from(token.split('.')[1], 'base64url'));
  check('the token is DPoP-bound to the machine key', tok.body.token_type === 'DPoP' && claims.cnf?.jkt === key.jkt);
  check('the token is addressed to lonk-api', [claims.aud].flat().includes('lonk-api'), JSON.stringify(claims.aud));
  check('the token carries the lonk-user role', claims.roles?.includes('lonk-user'), JSON.stringify(claims.roles));
  check('the token lives five minutes', claims.exp - claims.iat === 300, String(claims.exp - claims.iat));

  // --- the API as the machine ----------------------------------------------
  res = await api(key, token, 'POST', '/api/links', { url: 'https://example.com/smoke' });
  check('the machine can create a link', res.status === 201, `status ${res.status} ${await res.clone().text()}`);
  const link = await res.json();

  res = await fetch(`${LONK}/${link.id}`, { redirect: 'manual' });
  check('the short link redirects without credentials',
    res.status === 303 && res.headers.get('location') === 'https://example.com/smoke');

  res = await api(key, token, 'GET', '/api/links');
  const mine = await res.json();
  check('the link is listed under its owner',
    res.status === 200 && mine.length === 1 && mine[0].id === link.id && mine[0].owner_client === machine,
    JSON.stringify(mine));

  res = await api(key, token, 'GET', `/${link.id}/status`);
  check('the owner can probe the link', res.status === 200, `status ${res.status}`);

  res = await api(key, token, 'GET', '/api/links?all=true');
  check('a non-admin cannot list everything', res.status === 403, `status ${res.status}`);

  // --- a stolen token ------------------------------------------------------
  const body = JSON.stringify({ url: 'https://example.com/stolen' });
  const post = (headers) => fetch(`${LONK}/api/links`, {
    method: 'POST', headers: { 'Content-Type': 'application/json', ...headers }, body,
  });
  res = await post({ Authorization: `Bearer ${token}` });
  check('the token is refused as a plain bearer token', res.status === 401, `status ${res.status}`);
  res = await post({ Authorization: `DPoP ${token}` });
  check('the token is refused without a proof', res.status === 401, `status ${res.status}`);
  const thief = await newKey('thief');
  res = await post({ Authorization: `DPoP ${token}`, DPoP: await proof(thief, 'POST', `${LONK}/api/links`, token) });
  check('the token is refused with another key\'s proof', res.status === 401, `status ${res.status}`);
  const once = await proof(key, 'POST', `${LONK}/api/links`, token);
  res = await post({ Authorization: `DPoP ${token}`, DPoP: once });
  const replayed = await res.json();
  check('a proof works once', res.status === 201, `status ${res.status}`);
  res = await post({ Authorization: `DPoP ${token}`, DPoP: once });
  check('the same proof is refused when replayed', res.status === 401, `status ${res.status}`);

  // --- a second machine cannot touch the first one's links -----------------
  const otherKey = await newKey('other-key');
  const otherFile = join(tmp, 'other.jwk.json');
  writeFileSync(otherFile, JSON.stringify({ ...otherKey.jwk, kid: otherKey.kid, use: 'sig', alg: 'ES256' }));
  script('add-machine.sh', other, otherFile, '--admin');
  registered.push(other);
  const otherTok = (await getToken(other, otherKey)).body.access_token;
  check('a second machine gets its own token', Boolean(otherTok));

  const wrongKey = await getToken(machine, otherKey);
  check('a machine cannot get a token with another machine\'s key', wrongKey.status >= 400, `status ${wrongKey.status}`);

  // --- admin ---------------------------------------------------------------
  res = await api(otherKey, otherTok, 'GET', '/api/links?all=true');
  const everything = await res.json();
  check('an admin machine can list every link',
    res.status === 200 && everything.some((l) => l.id === link.id), `status ${res.status}`);

  // --- metadata, the reader role and ref ------------------------------------
  res = await api(key, token, 'POST', '/api/links', {
    url: 'https://example.com/meta?x=1', metadata: { order: 7 }, ref: true,
  });
  const tagged = await res.json();
  check('a link can carry metadata and a ref parameter',
    res.status === 201 && tagged.metadata?.order === 7 && tagged.ref === 'lonk', JSON.stringify(tagged));
  res = await fetch(`${LONK}/${tagged.id}`, { redirect: 'manual' });
  check('the redirect carries the slug and nothing of the metadata',
    res.headers.get('location') === `https://example.com/meta?x=1&lonk=${tagged.id}`
      && !JSON.stringify([...res.headers]).includes('order') && (await res.text()) === '',
    res.headers.get('location'));
  res = await fetch(`${LONK}/api/links/${tagged.id}`);
  check('metadata cannot be looked up without credentials', res.status === 401, `status ${res.status}`);
  res = await api(key, token, 'GET', '/api/links');
  check('the list leaves metadata out', !(await res.text()).includes('order'));

  const readerKey = await newKey('reader-key');
  const readerFile = join(tmp, 'reader.jwk.json');
  writeFileSync(readerFile, JSON.stringify({ ...readerKey.jwk, kid: readerKey.kid, use: 'sig', alg: 'ES256' }));
  const reader = `${machine}-reader`;
  script('add-machine.sh', reader, readerFile, '--reader');
  registered.push(reader);
  const readerTok = (await getToken(reader, readerKey)).body.access_token;
  const readerClaims = JSON.parse(Buffer.from(readerTok.split('.')[1], 'base64url'));
  check('a reader machine holds only the lonk-reader role',
    readerClaims.roles?.includes('lonk-reader') && !readerClaims.roles.includes('lonk-user'),
    JSON.stringify(readerClaims.roles));
  res = await api(readerKey, readerTok, 'GET', `/api/links/${tagged.id}`);
  const looked = await res.json();
  check('a reader can look up another machine\'s link and its metadata',
    res.status === 200 && looked.metadata?.order === 7 && looked.url === 'https://example.com/meta?x=1'
      && res.headers.get('cache-control') === 'no-store',
    JSON.stringify(looked));
  res = await api(readerKey, readerTok, 'POST', '/api/links', { url: 'https://example.com/reader' });
  check('a reader cannot create links', res.status === 403, `status ${res.status}`);
  res = await api(readerKey, readerTok, 'GET', '/api/links');
  check('a reader cannot list links', res.status === 403, `status ${res.status}`);
  res = await api(readerKey, readerTok, 'DELETE', `/api/links/${tagged.id}`);
  check('a reader cannot delete links', res.status === 403, `status ${res.status}`);
  // --- pointers -------------------------------------------------------------
  res = await api(otherKey, otherTok, 'POST', `/api/links/${tagged.id}/pointers`, {});
  check('an admin cannot point at a link that does not allow it', res.status === 409, `status ${res.status}`);
  res = await api(key, token, 'POST', '/api/links', {
    url: 'https://example.com/pointed', metadata: { order: 8 }, pointable: true, expires_in: 1,
  });
  const pointable = await res.json();
  check('a link can allow pointers', res.status === 201 && pointable.pointable === true, JSON.stringify(pointable));
  res = await api(key, token, 'POST', `/api/links/${pointable.id}/pointers`, {});
  check('its owner cannot create a pointer', res.status === 403, `status ${res.status}`);
  await new Promise((resolve) => setTimeout(resolve, 2100));
  res = await fetch(`${LONK}/${pointable.id}`, { redirect: 'manual' });
  check('the link expires', res.status === 404, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'POST', `/api/links/${pointable.id}/pointers`, { expires_in: 3600 });
  const pointer = await res.json();
  check('an admin points a new link at the expired one',
    res.status === 201 && pointer.points_to === pointable.id && pointer.metadata?.order === 8 && pointer.id !== pointable.id,
    JSON.stringify(pointer));
  res = await fetch(`${LONK}/${pointer.id}`, { redirect: 'manual' });
  check('the pointer redirects where the old link did',
    res.status === 303 && res.headers.get('location') === 'https://example.com/pointed');
  res = await fetch(`${LONK}/${pointable.id}`, { redirect: 'manual' });
  check('the old short link stays expired', res.status === 404, `status ${res.status}`);
  res = await api(key, token, 'DELETE', `/api/links/${pointable.id}`);
  check('the owner deletes the old link', res.status === 204, `status ${res.status}`);
  res = await api(readerKey, readerTok, 'GET', `/api/links/${pointer.id}`);
  check('the pointer and its metadata outlive the old link',
    res.status === 200 && (await res.json()).metadata?.order === 8, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'DELETE', `/api/links/${pointer.id}`);
  check('the admin tidies the pointer away', res.status === 204, `status ${res.status}`);

  // --- pointer limits -------------------------------------------------------
  res = await api(key, token, 'POST', '/api/links', {
    url: 'https://example.com/limited', pointable: true, max_live_pointers: 1, max_total_pointers: 2,
  });
  const limited = await res.json();
  check('a link can limit its pointers',
    res.status === 201 && limited.max_live_pointers === 1 && limited.max_total_pointers === 2,
    JSON.stringify(limited));
  res = await api(key, token, 'POST', '/api/links', { url: 'https://example.com/x', max_live_pointers: 1 });
  check('a limit needs a pointable link', res.status === 400, `status ${res.status}`);
  res = await api(key, token, 'POST', '/api/links', {
    url: 'https://example.com/x', pointable: true, max_total_pointers: 65536,
  });
  check('a limit above 65535 is refused', res.status === 400, `status ${res.status}`);
  const pointAt = (id) => api(otherKey, otherTok, 'POST', `/api/links/${id}/pointers`, {});
  res = await pointAt(limited.id);
  const firstPointer = await res.json();
  check('the first pointer is made', res.status === 201, `status ${res.status}`);
  res = await pointAt(firstPointer.id);
  check('a second live pointer is refused, also via the first',
    res.status === 409 && (await res.json()).error.includes('live pointers'), `status ${res.status}`);
  res = await api(otherKey, otherTok, 'DELETE', `/api/links/${firstPointer.id}`);
  res = await pointAt(limited.id);
  const secondPointer = await res.json();
  check('deleting a pointer frees the live slot', res.status === 201, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'DELETE', `/api/links/${secondPointer.id}`);
  res = await pointAt(limited.id);
  check('the total limit is not freed by deleting',
    res.status === 409 && (await res.json()).error === 'this link has reached its limit of pointers',
    `status ${res.status}`);
  res = await api(otherKey, otherTok, 'GET', `/api/links/${limited.id}`);
  const usage = (await res.json()).pointers;
  check('an admin sees the counts', usage?.live === 0 && usage?.total === 2, JSON.stringify(usage));
  res = await api(key, token, 'GET', `/api/links/${limited.id}`);
  check('the owner does not', res.status === 200 && (await res.json()).pointers === undefined);
  res = await api(key, token, 'DELETE', `/api/links/${limited.id}`);
  check('the owner tidies the limited link away', res.status === 204, `status ${res.status}`);

  // Disabling: the link is kept but does not redirect; an admin's disable holds.
  res = await api(key, token, 'POST', `/api/links/${tagged.id}/disable`);
  check('the owner disables a link', res.status === 204, `status ${res.status}`);
  res = await fetch(`${LONK}/${tagged.id}`, { redirect: 'manual' });
  check('a disabled link does not redirect', res.status === 404, `status ${res.status}`);
  res = await api(key, token, 'GET', `/api/links/${tagged.id}`);
  check('its owner sees it is disabled', (await res.json()).disabled === true);
  res = await api(key, token, 'POST', `/api/links/${tagged.id}/enable`);
  check('the owner enables it again', res.status === 204, `status ${res.status}`);
  await api(otherKey, otherTok, 'POST', `/api/links/${tagged.id}/disable`);
  res = await api(key, token, 'POST', `/api/links/${tagged.id}/enable`);
  check('an owner cannot undo an admin\'s disable', res.status === 403, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'POST', `/api/links/${tagged.id}/enable`);
  check('the admin can', res.status === 204, `status ${res.status}`);
  res = await fetch(`${LONK}/${tagged.id}`, { redirect: 'manual' });
  check('the enabled link redirects again', res.status === 303, `status ${res.status}`);

  // Bulk create: each link stands alone, results come back in order.
  res = await api(key, token, 'POST', '/api/links/bulk', {
    links: [{ url: 'https://example.com/bulk-1' }, { url: 'not a url' }, { url: 'https://example.com/bulk-3' }],
  });
  const bulk = res.status === 200 ? await res.json() : [];
  check('a bulk request creates what it can and reports the rest',
    bulk.length === 3 && bulk[0].id && bulk[1].status === 400 && bulk[2].id, `status ${res.status}`);
  for (const made of bulk.filter((r) => r.id)) {
    res = await api(key, token, 'DELETE', `/api/links/${made.id}`);
    check('a bulk-made link is the owner\'s to delete', res.status === 204, `status ${res.status}`);
  }

  // Audit log: admins see who changed what; nothing a link carries is in it.
  res = await api(otherKey, otherTok, 'GET', `/api/audit?link=${tagged.id}`);
  const trail = res.status === 200 ? await res.json() : [];
  check('an admin reads the audit log for a link',
    trail.some((e) => e.action === 'link.create') && trail.some((e) => e.action === 'link.disable'),
    `status ${res.status}, ${trail.length} entries`);
  check('the log does not repeat destinations or metadata',
    !JSON.stringify(trail).includes('example.com') && !JSON.stringify(trail).includes('order'));
  res = await api(key, token, 'GET', '/api/audit');
  check('a non-admin cannot read it', res.status === 403, `status ${res.status}`);

  // Custom slugs: by default an admin's to choose.
  const chosen = `smoke-${Date.now()}`;
  res = await api(key, token, 'POST', '/api/links', { url: 'https://example.com/slug', slug: chosen });
  check('a user cannot choose a slug by default', res.status === 403, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'POST', '/api/links', { url: 'https://example.com/slug', slug: chosen });
  check('an admin can', res.status === 201 && (await res.json()).id === chosen, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'POST', '/api/links', { url: 'https://example.com/slug', slug: chosen });
  check('a taken slug is refused', res.status === 409, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'POST', '/api/links', { url: 'https://example.com/slug', slug: 'api' });
  check('a reserved slug is refused', res.status === 400, `status ${res.status}`);
  res = await fetch(`${LONK}/${chosen}`, { redirect: 'manual' });
  check('the chosen slug redirects', res.status === 303, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'DELETE', `/api/links/${chosen}`);
  check('the admin tidies it away', res.status === 204, `status ${res.status}`);

  // Visit counts: only following the link counts, and only its owner and admins see them.
  res = await api(key, token, 'GET', `/api/links/${tagged.id}`);
  const visitsBefore = (await res.json()).visits?.count;
  await fetch(`${LONK}/${tagged.id}`, { redirect: 'manual' });
  await fetch(`${LONK}/${tagged.id}`, { redirect: 'manual' });
  await fetch(`${LONK}/${tagged.id}`, { method: 'HEAD', redirect: 'manual' });
  await fetch(`${LONK}/${tagged.id}/qr`);
  res = await api(key, token, 'GET', `/api/links/${tagged.id}`);
  const visits = (await res.json()).visits;
  check('following a link is counted, HEAD and the QR code are not',
    visits?.count === visitsBefore + 2 && typeof visits?.last === 'string', JSON.stringify(visits));
  res = await api(readerKey, readerTok, 'GET', `/api/links/${tagged.id}`);
  check('a reader is not told the visits', res.status === 200 && (await res.json()).visits === undefined);

  res = await api(key, token, 'DELETE', `/api/links/${tagged.id}`);
  check('the owner tidies the link away', res.status === 204, `status ${res.status}`);

  // --- delete --------------------------------------------------------------
  res = await api(key, token, 'DELETE', `/api/links/${link.id}`);
  check('the owner can delete the link', res.status === 204, `status ${res.status}`);
  res = await fetch(`${LONK}/${link.id}`, { redirect: 'manual' });
  check('the deleted link no longer redirects', res.status === 404, `status ${res.status}`);
  res = await api(otherKey, otherTok, 'DELETE', `/api/links/${replayed.id}`);
  check('an admin can delete someone else\'s link', res.status === 204, `status ${res.status}`);

  // --- revocation ----------------------------------------------------------
  script('rm-machine.sh', machine);
  tok = await getToken(machine, key);
  check('a disabled machine gets no new token', tok.status >= 400, `status ${tok.status}`);

  console.log(`\n${passed} checks passed`);
} finally {
  for (const name of registered) {
    try { script('rm-machine.sh', name, '--delete'); } catch { /* best effort */ }
  }
  rmSync(tmp, { recursive: true, force: true });
}
