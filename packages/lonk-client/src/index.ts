/** A single response-header pair attached to a link's 303 redirect. */
export type HeaderPair = [name: string, value: string];

export interface CreateLinkRequest {
  url: string;
  headers?: HeaderPair[];
  /** Seconds from now until the link stops working. Omit for a link that never expires. */
  expires_in?: number;
  /**
   * The slug to give the link, in place of a generated one: 3 to 64
   * letters, digits, `-` or `_`. The server decides who may choose (by
   * default only admins; see `Whoami.custom_slugs`) and rejects with status
   * 403 otherwise, or 409 if the slug is taken.
   */
  slug?: string;
  /**
   * An opaque JSON object stored with the link. Only `getLink` returns it;
   * nothing a visitor of the short link can see reveals it. Needs a server
   * with auth on. Not a place for secrets: it is stored as plain text.
   */
  metadata?: Record<string, unknown>;
  /**
   * Append the link's slug to the destination as a query parameter when the
   * link is followed: `true` for the server's parameter name (normally
   * `lonk`), or a name of your own.
   */
  ref?: boolean | string;
  /**
   * Whether an admin may later create a pointer to this link (a new link
   * that takes over from it). Omit for the server's default. Cannot be
   * changed afterwards.
   */
  pointable?: boolean;
  /**
   * The most pointers to this link that may be live at once, from 1 to
   * 65535, counting pointers made from its pointers. `null` for no limit;
   * omit for the server's default. Only for a link that is `pointable`.
   * Cannot be changed afterwards.
   */
  max_live_pointers?: number | null;
  /**
   * The most pointers to this link that may ever be made, live or not.
   * Same values as `max_live_pointers`. Expired and deleted pointers still
   * count, so this bounds how many times the link can be refreshed.
   */
  max_total_pointers?: number | null;
}

/**
 * What became of one link of `createLinks`: the created link, or the status
 * and message `createLink` would have rejected with.
 */
export type BulkResult = LinkResponse | { status: number; error: string };

/** Whether a `createLinks` result is a created link. */
export function wasCreated(result: BulkResult): result is LinkResponse {
  return 'id' in result;
}

export interface CreatePointerRequest {
  /** Seconds from now until the pointer stops working. Omit for one that never expires. */
  expires_in?: number;
  /** The slug to give the pointer, in place of a generated one. */
  slug?: string;
}

export interface LinkResponse {
  id: string;
  url: string;
  short_url: string;
  qr_url: string;
  headers: HeaderPair[];
  /** UTC, `YYYY-MM-DD HH:MM:SS`. Absent on a link that never expires. */
  expires_at?: string;
  /** The metadata as stored, if any was sent. */
  metadata?: Record<string, unknown>;
  /** Name of the query parameter that carries the slug to the destination. */
  ref?: string;
  /** Present and `true` if an admin may create pointers to this link. */
  pointable?: boolean;
  /** For a pointer: the slug of the link it was copied from, which may no longer exist. */
  points_to?: string;
  /** The most pointers to this link's original that may be live at once. Absent: no limit. */
  max_live_pointers?: number;
  /** The most pointers to this link's original that may ever be made. Absent: no limit. */
  max_total_pointers?: number;
}

export interface ValidResponse {
  valid: boolean;
  error?: string;
}

export interface StatusResponse {
  id: string;
  url: string;
  alive: boolean;
  http_status?: number;
  error?: string;
}

/** One of the caller's links, as listed by `listLinks`. */
export interface LinkSummary {
  id: string;
  url: string;
  /** UTC, `YYYY-MM-DD HH:MM:SS`. */
  created_at: string;
  headers: HeaderPair[];
  /** Issuer subject of the creator; absent on links made before auth was on. */
  owner_sub?: string;
  /** OAuth client the creator used. */
  owner_client?: string;
  /** UTC, `YYYY-MM-DD HH:MM:SS`. Absent on a link that never expires. */
  expires_at?: string;
  /** Present and `true` once the link has passed `expires_at` and no longer redirects. */
  expired?: boolean;
  /** Name of the query parameter that carries the slug to the destination. */
  ref?: string;
  /** Present and `true` if an admin may create pointers to this link. */
  pointable?: boolean;
  /** For a pointer: the slug of the link it was copied from, which may no longer exist. */
  points_to?: string;
  /** The most pointers to this link's original that may be live at once. Absent: no limit. */
  max_live_pointers?: number;
  /** The most pointers to this link's original that may ever be made. Absent: no limit. */
  max_total_pointers?: number;
  /** How often the link has been followed. Sent to its owner and to admins only. */
  visits?: VisitCounts;
  /**
   * Present and `true` if the link has been switched off: it does not
   * redirect, but is kept and can be switched back on.
   */
  disabled?: boolean;
}

/**
 * How often a link has been followed. A visit is a `GET` of the short link
 * that redirected; nothing about the visitor is recorded.
 */
export interface VisitCounts {
  count: number;
  /** UTC, `YYYY-MM-DD HH:MM:SS`. Absent if never followed. */
  last?: string;
  /**
   * Visits to the link's original and all its pointers together. Sent to
   * admins only, by `getLink`, for a link that allows pointers.
   */
  family?: number;
}

/** The caller as the server sees them, from `whoami`. */
export interface Whoami {
  sub: string;
  client: string;
  /** Any of `lonk-user`, `lonk-admin`, `lonk-reader`. */
  roles: string[];
  /** Present and `true` if the caller may choose the slug of a link they create. */
  custom_slugs?: boolean;
  /**
   * The caller's unexpired links against the most they may have. Absent if
   * the server sets no limit, and for admins, who have none. Creating a
   * link at the limit rejects with status 409.
   */
  quota?: { used: number; max: number };
}

/** One link as `getLink` returns it: a list row plus its metadata. */
export interface LinkDetail extends LinkSummary {
  /**
   * Whatever the link's creator stored. Treat it as untrusted input, and if
   * the slug reached you in a query parameter, check `url` is the URL you
   * are serving before relying on it: anyone can put any slug there.
   */
  metadata?: Record<string, unknown>;
  /**
   * How many pointers the link's original has. Sent to admins only, and
   * only for a link that allows pointers.
   */
  pointers?: PointerCounts;
}

/** Pointers to one original, counting pointers made from its pointers. */
export interface PointerCounts {
  /** Existing and not expired. */
  live: number;
  /** Ever made, including expired and deleted ones. */
  total: number;
}

/** One change recorded by the server, from `auditLog`. */
export interface AuditEntry {
  /** Increases with time; pass the last one seen as `before` for the next page. */
  id: number;
  /** UTC, `YYYY-MM-DD HH:MM:SS`. */
  at: string;
  actor_sub: string;
  actor_client: string;
  /** `link.create`, `link.delete`, `link.disable`, `link.enable` or `pointer.create`. */
  action: string;
  link_id?: string;
  /** A few facts about the change; never a destination, headers or metadata. */
  detail?: Record<string, unknown>;
}

export interface AuditOptions {
  /** Only changes to the link with this slug. */
  link?: string;
  /** Only changes made by this `sub`. */
  actor?: string;
  action?: string;
  /** The `id` of the last entry of the previous page. */
  before?: number;
  /** 1 to 500; the server's default is 100. */
  limit?: number;
}

export interface ListLinksOptions {
  /** Every link, whoever owns it. Needs the `lonk-admin` role. */
  all?: boolean;
  /** Another owner's links, by issuer subject. Needs the `lonk-admin` role. */
  owner?: string;
  /** Page on: pass the `id` of the last link of the previous page. */
  before?: string;
  /** 1 to 500; the server defaults to 100. */
  limit?: number;
}

/**
 * What a server with auth on says about logging in to it (RFC 9728
 * protected-resource metadata plus lonk's own members).
 */
export interface AuthMetadata {
  resource: string;
  /** The token issuer; lonk names exactly one. */
  authorization_servers: string[];
  dpop_bound_access_tokens_required: boolean;
  tls_client_certificate_bound_access_tokens: boolean;
  lonk_audience: string;
  /** Public client a browser UI should sign in with. */
  lonk_web_client_id: string;
  /** Public client `lonk login` uses. */
  lonk_cli_client_id: string;
}

/**
 * Supplies the headers that authenticate one request, typically
 * `Authorization: DPoP <token>` and a fresh `DPoP` proof. `url` is absolute
 * when the page's location is known, since a proof has to name it.
 */
export type AuthHook = (method: string, url: string) => Promise<Record<string, string>>;

export interface ClientOptions {
  /** Called for every route that needs a login when the server has auth on. */
  auth?: AuthHook;
}

/** Thrown for transport failures (no `status`) and non-2xx responses (with `status`). */
export class LonkError extends Error {
  constructor(
    message: string,
    readonly status?: number,
  ) {
    super(message);
    this.name = 'LonkError';
  }
}

export interface LonkClient {
  createLink(req: CreateLinkRequest): Promise<LinkResponse>;
  /**
   * Create several links in one request (the server's limit is 100 unless
   * it says otherwise; more rejects with status 413). Each is created or
   * refused by itself; the results are in the order given. Resolves even
   * if every link was refused: check each with `wasCreated`.
   */
  createLinks(reqs: CreateLinkRequest[]): Promise<BulkResult[]>;
  validateUrl(url: string): Promise<ValidResponse>;
  linkStatus(id: string): Promise<StatusResponse>;
  /** The caller's own links, newest first. Only on a server with auth on. */
  listLinks(options?: ListLinksOptions): Promise<LinkSummary[]>;
  /**
   * One link with its metadata: the caller's own, or with the `lonk-reader`
   * role any live link. Rejects with status 404 for anything else, and on
   * a server with auth off.
   */
  getLink(id: string): Promise<LinkDetail>;
  /**
   * Who the caller is and which lonk roles they hold, for deciding what to
   * show. Only on a server with auth on (404 otherwise).
   */
  whoami(): Promise<Whoami>;
  /**
   * Create a pointer: a new link, owned by the caller, with the destination,
   * headers, ref and metadata of link `id` (expired or not) and an expiry
   * of its own. Needs the `lonk-admin` role and a link that is `pointable`
   * (409 otherwise).
   */
  createPointer(id: string, req?: CreatePointerRequest): Promise<LinkResponse>;
  /**
   * Who changed what, newest first. Admins only: rejects with status 403
   * for anyone else, and 404 on a server with auth off.
   */
  auditLog(options?: AuditOptions): Promise<AuditEntry[]>;
  /** Delete one of the caller's links. Only on a server with auth on. */
  deleteLink(id: string): Promise<void>;
  /**
   * Switch one of the caller's links off without deleting it: it stops
   * redirecting and keeps everything else. Only on a server with auth on.
   */
  disableLink(id: string): Promise<void>;
  /**
   * Switch a disabled link back on. Rejects with status 403 for an owner
   * whose link an admin disabled.
   */
  enableLink(id: string): Promise<void>;
  /**
   * What a caller who is not signed in may do. `custom_slugs` is `true` on
   * a server with auth off that lets everyone choose slugs; with auth on,
   * ask `whoami` instead. Resolves to `{}` on a server too old to say.
   */
  features(): Promise<{ auth?: boolean; custom_slugs?: boolean }>;
  /** How to log in to this server, or `null` if it has auth off. */
  authMetadata(): Promise<AuthMetadata | null>;
  /** `${base}/${id}` — the short link itself. */
  shortUrl(id: string): string;
  /** `${base}/${id}/qr` — the SVG QR code. */
  qrUrl(id: string): string;
}

async function request<T>(url: string, init?: RequestInit): Promise<T> {
  let res: Response;
  try {
    res = await fetch(url, init);
  } catch {
    throw new LonkError('request failed - is the server up?');
  }
  const body = await res.json().catch(() => undefined);
  if (!res.ok) {
    const message =
      body && typeof body.error === 'string'
        ? body.error
        : `server returned ${res.status}`;
    throw new LonkError(message, res.status);
  }
  return body as T;
}

/**
 * Create a client for a lonk server. `baseUrl` defaults to "" (same-origin),
 * which is correct both for the bundled UI and for bespoke UIs served via
 * LONK_WEB_DIR. Pass e.g. "https://s.example.com" for cross-origin use.
 * For a server with auth on, pass `{ auth }`.
 */
export function createClient(baseUrl = '', options: ClientOptions = {}): LonkClient {
  const base = baseUrl.replace(/\/+$/, '');

  /** A request to a route that needs a login when auth is on. */
  async function authed<T>(method: string, url: string, body?: unknown): Promise<T> {
    const headers: Record<string, string> = {};
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    if (options.auth) {
      const absolute = typeof location === 'undefined' ? url : new URL(url, location.href).href;
      Object.assign(headers, await options.auth(method, absolute));
    }
    return request<T>(url, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  }

  return {
    createLink: (req) => authed<LinkResponse>('POST', `${base}/api/links`, req),
    createLinks: (reqs) =>
      authed<BulkResult[]>('POST', `${base}/api/links/bulk`, { links: reqs }),
    validateUrl: (url) =>
      request<ValidResponse>(`${base}/api/valid`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ url }),
      }),
    linkStatus: (id) => authed<StatusResponse>('GET', `${base}/${id}/status`),
    listLinks: (opts = {}) => {
      const query = new URLSearchParams();
      if (opts.all) query.set('all', 'true');
      if (opts.owner !== undefined) query.set('owner', opts.owner);
      if (opts.before !== undefined) query.set('before', opts.before);
      if (opts.limit !== undefined) query.set('limit', String(opts.limit));
      const suffix = query.size ? `?${query}` : '';
      return authed<LinkSummary[]>('GET', `${base}/api/links${suffix}`);
    },
    getLink: (id) => authed<LinkDetail>('GET', `${base}/api/links/${encodeURIComponent(id)}`),
    createPointer: (id, req = {}) =>
      authed<LinkResponse>('POST', `${base}/api/links/${encodeURIComponent(id)}/pointers`, req),
    whoami: () => authed<Whoami>('GET', `${base}/api/whoami`),
    auditLog: (opts = {}) => {
      const query = new URLSearchParams();
      for (const [name, value] of Object.entries(opts)) {
        if (value !== undefined) query.set(name, String(value));
      }
      const suffix = query.size > 0 ? `?${query}` : '';
      return authed<AuditEntry[]>('GET', `${base}/api/audit${suffix}`);
    },
    deleteLink: (id) => authed<void>('DELETE', `${base}/api/links/${encodeURIComponent(id)}`),
    disableLink: (id) =>
      authed<void>('POST', `${base}/api/links/${encodeURIComponent(id)}/disable`),
    enableLink: (id) => authed<void>('POST', `${base}/api/links/${encodeURIComponent(id)}/enable`),
    features: async () => {
      try {
        return await request<{ auth?: boolean; custom_slugs?: boolean }>(`${base}/api/features`);
      } catch (err) {
        if (err instanceof LonkError && err.status === 404) return {};
        throw err;
      }
    },
    authMetadata: async () => {
      try {
        return await request<AuthMetadata>(`${base}/.well-known/oauth-protected-resource`);
      } catch (err) {
        if (err instanceof LonkError && err.status === 404) return null;
        throw err;
      }
    },
    shortUrl: (id) => `${base}/${id}`,
    qrUrl: (id) => `${base}/${id}/qr`,
  };
}
