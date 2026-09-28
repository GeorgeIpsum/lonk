// Browser sign-in for a lonk server with auth on: authorization code with
// PKCE against the server's token issuer, with DPoP-bound tokens.

import type { AuthMetadata } from 'lonk-client';
import { forgetKey, loadKey, proof, thumbprint } from './dpop';

const PENDING = 'lonk.auth.pending';
const SESSION = 'lonk.auth.session';
// Renew a token this long before it runs out.
const EXPIRY_MARGIN_MS = 30_000;

interface Endpoints {
  issuer: string;
  authorization_endpoint: string;
  token_endpoint: string;
  end_session_endpoint?: string;
}

interface Tokens {
  access_token: string;
  refresh_token?: string;
  id_token?: string;
  /** Milliseconds since the epoch. */
  expires_at: number;
}

export class SignedOutError extends Error {
  constructor() {
    super('Your session has ended. Sign in again.');
    this.name = 'SignedOutError';
  }
}

function randomString(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  return btoa(String.fromCharCode(...bytes))
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=+$/, '');
}

async function challenge(verifier: string): Promise<string> {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier));
  return btoa(String.fromCharCode(...new Uint8Array(digest)))
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=+$/, '');
}

function read<T>(key: string): T | null {
  try {
    return JSON.parse(sessionStorage.getItem(key) ?? 'null') as T | null;
  } catch {
    return null;
  }
}

export interface Auth {
  /** Who is signed in, for display; `null` when nobody is. */
  user(): string | null;
  /** Leave for the issuer's login page. */
  signIn(): Promise<void>;
  /** Forget the session here and end it at the issuer. */
  signOut(): Promise<void>;
  /** Headers that authenticate one API request. Throws `SignedOutError`. */
  headers(method: string, url: string): Promise<Record<string, string>>;
  /** Drop the session after the server refused it. */
  expire(): void;
}

/**
 * Set up sign-in for the server described by `meta`. If the page was just
 * opened by the issuer redirecting back, this finishes that sign-in; a
 * failure there is thrown, and calling `startAuth` again starts clean.
 */
export async function startAuth(meta: AuthMetadata): Promise<Auth> {
  const issuer = meta.authorization_servers[0].replace(/\/+$/, '');
  const clientId = meta.lonk_web_client_id;
  // The app is one page; the issuer sends people back to its root.
  const redirectUri = `${location.origin}/`;

  const response = await fetch(`${issuer}/.well-known/openid-configuration`);
  if (!response.ok) throw new Error(`Cannot reach the login service (${response.status}).`);
  const endpoints = (await response.json()) as Endpoints;
  // The document must be the issuer's own, or anything in it could be forged.
  if (endpoints.issuer?.replace(/\/+$/, '') !== issuer) {
    throw new Error('The login service is not the one this server names.');
  }

  let tokens = read<Tokens>(SESSION);
  let renewing: Promise<Tokens> | null = null;

  function save(next: Tokens | null) {
    tokens = next;
    if (next) sessionStorage.setItem(SESSION, JSON.stringify(next));
    else sessionStorage.removeItem(SESSION);
  }

  /** POST to the token endpoint with a proof, retrying once if it wants a nonce. */
  async function tokenRequest(form: Record<string, string>): Promise<Tokens> {
    const pair = await loadKey();
    const send = async (nonce?: string) =>
      fetch(endpoints.token_endpoint, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/x-www-form-urlencoded',
          DPoP: await proof(pair, 'POST', endpoints.token_endpoint, { nonce }),
        },
        body: new URLSearchParams({ ...form, client_id: clientId }),
      });
    let res = await send();
    const nonce = res.headers.get('DPoP-Nonce');
    if (!res.ok && nonce) res = await send(nonce);
    const body = await res.json().catch(() => ({}));
    if (!res.ok) {
      if (body.error === 'invalid_grant') throw new SignedOutError();
      throw new Error(body.error_description ?? body.error ?? `Login failed (${res.status}).`);
    }
    if (String(body.token_type).toLowerCase() !== 'dpop') {
      throw new Error('The login service issued a token that is not DPoP-bound.');
    }
    return {
      access_token: body.access_token,
      // The issuer may rotate the refresh token or leave it as it was.
      refresh_token: body.refresh_token ?? form.refresh_token,
      id_token: body.id_token ?? tokens?.id_token,
      expires_at: Date.now() + (body.expires_in ?? 60) * 1000,
    };
  }

  // Back from the issuer?
  const params = new URLSearchParams(location.search);
  const pending = read<{ state: string; verifier: string }>(PENDING);
  if (pending && params.get('state') === pending.state) {
    sessionStorage.removeItem(PENDING);
    // Take the one-time code out of the address bar and history.
    history.replaceState(null, '', location.pathname);
    const error = params.get('error');
    if (error) {
      throw new Error(
        error === 'access_denied'
          ? 'Sign-in was cancelled.'
          : (params.get('error_description') ?? `Sign-in failed (${error}).`),
      );
    }
    // RFC 9207: when the issuer names itself in the response, it must match.
    const from = params.get('iss');
    if (from && from.replace(/\/+$/, '') !== issuer) {
      throw new Error('The sign-in response came from the wrong login service.');
    }
    save(
      await tokenRequest({
        grant_type: 'authorization_code',
        code: params.get('code') ?? '',
        redirect_uri: redirectUri,
        code_verifier: pending.verifier,
      }),
    );
  }

  async function current(): Promise<Tokens> {
    if (!tokens) throw new SignedOutError();
    if (tokens.expires_at - Date.now() > EXPIRY_MARGIN_MS) return tokens;
    if (!tokens.refresh_token) {
      save(null);
      throw new SignedOutError();
    }
    // One renewal at a time: a rotated refresh token only works once.
    renewing ??= tokenRequest({
      grant_type: 'refresh_token',
      refresh_token: tokens.refresh_token,
    })
      .then((next) => {
        save(next);
        return next;
      })
      .catch((err) => {
        if (err instanceof SignedOutError) save(null);
        throw err;
      })
      .finally(() => {
        renewing = null;
      });
    return renewing;
  }

  return {
    user() {
      if (!tokens) return null;
      try {
        // For display only; the server is what checks tokens.
        const payload = (tokens.id_token ?? tokens.access_token).split('.')[1];
        const text = atob(payload.replace(/-/g, '+').replace(/_/g, '/'));
        const claims = JSON.parse(decodeURIComponent(escape(text)));
        return claims.preferred_username ?? claims.name ?? claims.sub ?? 'signed in';
      } catch {
        return 'signed in';
      }
    },

    async signIn() {
      const pair = await loadKey();
      const state = randomString();
      const verifier = randomString();
      sessionStorage.setItem(PENDING, JSON.stringify({ state, verifier }));
      const url = new URL(endpoints.authorization_endpoint);
      url.search = new URLSearchParams({
        response_type: 'code',
        client_id: clientId,
        redirect_uri: redirectUri,
        scope: 'openid',
        state,
        code_challenge: await challenge(verifier),
        code_challenge_method: 'S256',
        // Ties the code itself to this page's key (RFC 9449 section 10).
        dpop_jkt: await thumbprint(pair),
      }).toString();
      location.assign(url);
    },

    async signOut() {
      const idToken = tokens?.id_token;
      save(null);
      await forgetKey().catch(() => {});
      if (!endpoints.end_session_endpoint || !idToken) {
        location.reload();
        return;
      }
      const url = new URL(endpoints.end_session_endpoint);
      url.search = new URLSearchParams({
        client_id: clientId,
        id_token_hint: idToken,
        post_logout_redirect_uri: redirectUri,
      }).toString();
      location.assign(url);
    },

    async headers(method, url) {
      const { access_token } = await current();
      return {
        Authorization: `DPoP ${access_token}`,
        DPoP: await proof(await loadKey(), method, url, { accessToken: access_token }),
      };
    },

    expire() {
      save(null);
    },
  };
}
