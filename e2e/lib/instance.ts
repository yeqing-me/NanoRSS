// One NanoRSS under test: its own port and empty data directory, the one-time setup token it prints, an API
// session that speaks its cookie, CSRF and Origin rules, and the process's memory read from /proc.
import { type ChildProcess, spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';

export interface StartOptions {
  bin: string;
  /** Port to listen on; a free one when omitted. */
  port?: number;
  /** Ports besides 80/443 the fetcher may reach (the made-up origin's). */
  allowPorts?: number[];
  /** Pin the process to these CPUs (`taskset -c`), e.g. `0-3`: the runtime sizes its threads by them. */
  cpus?: string;
}

export interface Instance {
  base: string;
  pid: number;
  setupToken: string;
  /** Milliseconds from spawn until /healthz answered. */
  coldStartMs: number;
  /** Everything the process printed so far. */
  output(): string;
  stop(): Promise<number | null>;
}

async function freePort(): Promise<number> {
  const server = net.createServer();
  await new Promise<void>((ok) => server.listen(0, '127.0.0.1', ok));
  const { port } = server.address() as net.AddressInfo;
  await new Promise<void>((ok) => server.close(() => ok()));
  return port;
}

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

export async function startInstance(o: StartOptions): Promise<Instance> {
  // freePort binds and closes before the server binds, so a parallel worker
  // can take the port in between: retry on a fresh one when that happens.
  const attempts = o.port === undefined ? 3 : 1;
  let lastError: unknown;
  for (let attempt = 0; attempt < attempts; attempt++) {
    const port = o.port ?? (await freePort());
    try {
      return await startOnPort(o, port);
    } catch (e) {
      lastError = e;
      if (o.port !== undefined || !/address already in use|EADDRINUSE|os error 98/i.test(String(e))) throw e;
    }
  }
  throw lastError;
}

async function startOnPort(o: StartOptions, port: number): Promise<Instance> {
  const base = `http://localhost:${port}`;
  const dataDir = mkdtempSync(path.join(tmpdir(), 'nanorss-test-'));
  const env = {
    ...process.env,
    NANORSS_DATA_DIR: dataDir,
    NANORSS_BASE_URL: base,
    NANORSS_LISTEN: `127.0.0.1:${port}`,
    NANORSS_LOG: 'info',
    NANORSS_LOG_FORMAT: 'json',
    NANORSS_FETCH_ALLOW_PORTS: ['80', '443', ...(o.allowPorts ?? []).map(String)].join(','),
  };
  const t0 = performance.now();
  // taskset execs the binary, so the pid stays the server's
  const child: ChildProcess = o.cpus
    ? spawn('taskset', ['-c', o.cpus, o.bin, 'serve'], { env, stdio: ['ignore', 'pipe', 'pipe'] })
    : spawn(o.bin, ['serve'], { env, stdio: ['ignore', 'pipe', 'pipe'] });
  let log = '';
  const exited = new Promise<number | null>((ok) => child.once('exit', (code) => ok(code)));
  const stop = async (): Promise<number | null> => {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill('SIGTERM');
      const timer = setTimeout(() => child.kill('SIGKILL'), 10_000);
      await exited;
      clearTimeout(timer);
    }
    rmSync(dataDir, { recursive: true, force: true });
    return child.exitCode;
  };

  try {
    const setupToken = await new Promise<string>((ok, fail) => {
      // cleared on every way out, so a settled wait never leaves a 30 s timer holding the process open
      const timer = setTimeout(() => fail(new Error('no setup token after 30 s')), 30_000);
      const read = (chunk: Buffer): void => {
        log += chunk.toString();
        const token = /setup_token["=: ]+([A-Za-z0-9_-]{8,})/.exec(log)?.[1];
        if (token) {
          clearTimeout(timer);
          ok(token);
        }
      };
      child.stdout?.on('data', read);
      child.stderr?.on('data', read);
      child.once('error', (e) => {
        clearTimeout(timer);
        fail(e);
      });
      void exited.then((code) => {
        clearTimeout(timer);
        fail(new Error(`nanorss exited with ${code}`));
      });
    });
    // it prints the token before it listens
    for (let i = 0; ; i++) {
      if (await fetch(`${base}/healthz`).then((r) => r.ok, () => false)) break;
      if (i === 3000) throw new Error('the server did not start listening');
      await sleep(10);
    }
    const coldStartMs = Math.round(performance.now() - t0);
    return { base, pid: child.pid ?? 0, setupToken, coldStartMs, output: () => log, stop };
  } catch (e) {
    await stop();
    throw new Error(`${e instanceof Error ? e.message : e}\n--- server output ---\n${log}`);
  }
}

class ApiError extends Error {
  status: number;
  body: string;
  constructor(method: string, url: string, status: number, body: string) {
    super(`${method} ${url} -> ${status} ${body.slice(0, 300)}`);
    this.status = status;
    this.body = body;
  }
}

/** A signed-in (or about to be) API client: session cookie, CSRF token and Origin on every change. */
export class Api {
  base: string;
  cookie = '';
  csrf = '';

  constructor(base: string) {
    this.base = base;
  }

  async request<T>(method: string, url: string, body?: unknown, raw?: { text: string; type: string }): Promise<T> {
    const headers: Record<string, string> = { Accept: 'application/json' };
    if (this.cookie) headers.Cookie = this.cookie;
    if (method !== 'GET') {
      headers.Origin = this.base;
      if (this.csrf) headers['X-CSRF-Token'] = this.csrf;
    }
    let payload: string | undefined;
    if (raw) {
      headers['Content-Type'] = raw.type;
      payload = raw.text;
    } else if (body !== undefined) {
      headers['Content-Type'] = 'application/json';
      payload = JSON.stringify(body);
    }
    const res = await fetch(`${this.base}${url}`, { method, headers, body: payload });
    const cookie = res.headers.get('set-cookie');
    if (cookie) this.cookie = cookie.split(';')[0];
    const text = await res.text();
    if (!res.ok) throw new ApiError(method, url, res.status, text);
    const type = res.headers.get('content-type') ?? '';
    return (type.includes('json') && text ? JSON.parse(text) : text) as T;
  }

  get = <T>(url: string): Promise<T> => this.request<T>('GET', `/api/v1${url}`);
  post = <T>(url: string, body?: unknown): Promise<T> => this.request<T>('POST', `/api/v1${url}`, body ?? {});
  patch = <T>(url: string, body: unknown): Promise<T> => this.request<T>('PATCH', `/api/v1${url}`, body);
  /** A page outside the API (public pages, the SPA). */
  page = (url: string): Promise<string> => this.request<string>('GET', url);

  async setup(token: string, username: string, password: string): Promise<void> {
    const state = await this.post<{ csrf_token: string }>('/auth/setup', { setup_token: token, username, password });
    this.csrf = state.csrf_token;
  }

  async login(username: string, password: string): Promise<void> {
    const state = await this.post<{ csrf_token: string }>('/auth/login', { username, password });
    this.csrf = state.csrf_token;
  }
}

export interface MemorySample {
  /** Resident set now, KiB. */
  rss: number;
  /** Peak resident set since start (VmHWM), KiB. */
  hwm: number;
  anon: number;
  file: number;
  threads: number;
}

/** /proc/<pid>/status in KiB; Linux only (throws elsewhere, so a budget cannot pass with fake zeros). */
export function readMemory(pid: number): MemorySample {
  if (process.platform !== 'linux') throw new Error('memory budgets need Linux (/proc/<pid>/status)');
  let status = '';
  try {
    status = readFileSync(`/proc/${pid}/status`, 'utf8');
  } catch (e) {
    throw new Error(`cannot read /proc/${pid}/status: ${e instanceof Error ? e.message : e}`);
  }
  const field = (name: string): number => Number(new RegExp(`^${name}:\\s+(\\d+)`, 'm').exec(status)?.[1] ?? 0);
  return {
    rss: field('VmRSS'),
    hwm: field('VmHWM'),
    anon: field('RssAnon'),
    file: field('RssFile'),
    threads: field('Threads'),
  };
}

/** Process CPU time (user + system) in milliseconds from /proc/<pid>/stat; Linux only. */
export function readCpuMs(pid: number): number {
  const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
  // The command name can contain spaces and parentheses; the fields follow the last ')'.
  const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
  // field 14 (utime) and 15 (stime) after state; USER_HZ is 100 on Linux.
  // shortcut: assumes USER_HZ=100, which is true on x86_64/aarch64 Linux.
  return Math.round(((Number(fields[11]) + Number(fields[12])) / 100) * 1000);
}

/** Samples memory every `everyMs` and keeps the highest thread count seen. */
export function watchMemory(pid: number, everyMs = 20): { maxThreads(): number; stop(): void } {
  let threads = 0;
  const timer = setInterval(() => {
    threads = Math.max(threads, readMemory(pid).threads);
  }, everyMs);
  return { maxThreads: () => threads, stop: () => clearInterval(timer) };
}
