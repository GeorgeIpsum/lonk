// DPoP (RFC 9449) in the browser: a P-256 key the page can sign with but
// never read, and the per-request proofs made with it.

const DB = 'lonk-auth';
const STORE = 'keys';
const KEY_ID = 'dpop';

function store(mode: IDBTransactionMode): Promise<IDBObjectStore> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open(DB, 1);
    open.onupgradeneeded = () => open.result.createObjectStore(STORE);
    open.onerror = () => reject(open.error);
    open.onsuccess = () => resolve(open.result.transaction(STORE, mode).objectStore(STORE));
  });
}

function done<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

/**
 * The page's signing key, created on first use. The private half is
 * non-extractable and lives in IndexedDB, so script (including injected
 * script) can use it while the page is open but cannot copy it elsewhere.
 */
export async function loadKey(): Promise<CryptoKeyPair> {
  const existing = await done<CryptoKeyPair | undefined>((await store('readonly')).get(KEY_ID));
  if (existing) return existing;
  const pair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, [
    'sign',
  ]);
  await done((await store('readwrite')).put(pair, KEY_ID));
  return pair;
}

export async function forgetKey(): Promise<void> {
  await done((await store('readwrite')).delete(KEY_ID));
}

function b64url(bytes: ArrayBuffer | Uint8Array): string {
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let binary = '';
  for (const byte of view) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

const encode = (value: unknown) => b64url(new TextEncoder().encode(JSON.stringify(value)));

async function sha256(text: string): Promise<string> {
  return b64url(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text)));
}

async function publicJwk(pair: CryptoKeyPair) {
  const { kty, crv, x, y } = await crypto.subtle.exportKey('jwk', pair.publicKey);
  return { kty, crv, x, y };
}

/** RFC 7638 thumbprint of the public key: what tokens get bound to. */
export async function thumbprint(pair: CryptoKeyPair): Promise<string> {
  const { kty, crv, x, y } = await publicJwk(pair);
  // Members in lexicographic order, no whitespace.
  return sha256(JSON.stringify({ crv, kty, x, y }));
}

export interface ProofOptions {
  /** The access token the request carries, when it carries one. */
  accessToken?: string;
  /** A nonce the server asked for in a `DPoP-Nonce` header. */
  nonce?: string;
}

/** A single-use proof for one request to `url` (its query is left out). */
export async function proof(
  pair: CryptoKeyPair,
  method: string,
  url: string,
  options: ProofOptions = {},
): Promise<string> {
  const target = new URL(url);
  const claims: Record<string, unknown> = {
    jti: crypto.randomUUID(),
    htm: method.toUpperCase(),
    htu: target.origin + target.pathname,
    iat: Math.floor(Date.now() / 1000),
  };
  if (options.accessToken) claims.ath = await sha256(options.accessToken);
  if (options.nonce) claims.nonce = options.nonce;
  const header = { typ: 'dpop+jwt', alg: 'ES256', jwk: await publicJwk(pair) };
  const signed = `${encode(header)}.${encode(claims)}`;
  // WebCrypto returns the raw r||s form that JWS wants.
  const signature = await crypto.subtle.sign(
    { name: 'ECDSA', hash: 'SHA-256' },
    pair.privateKey,
    new TextEncoder().encode(signed),
  );
  return `${signed}.${b64url(signature)}`;
}
