import {
  createTransformersEmbedder,
  defaultModelCacheDir,
  type Embedder,
  type EmbedderFactory,
  type EmbedderOptions,
} from "./embeddings.js";

const DEFAULT_MODEL_IDLE_MS = 5 * 60_000;

function nonNegativeMs(value: string | undefined, fallback: number): number {
  if (value === undefined || value.trim() === "") return fallback;
  const parsed = Number(value);
  return Number.isFinite(parsed) && parsed >= 0 ? parsed : fallback;
}

export interface ModelPoolOptions {
  factory?: EmbedderFactory;
  env?: NodeJS.ProcessEnv;
  idleMs?: number;
  now?: () => number;
}

export interface ModelLease {
  embedder: Embedder;
  /** Idempotently release this request's ownership of the resident model. */
  release(): void;
}

export interface ModelPoolStatus {
  modelLoaded: boolean;
  model: string | null;
  activeRefs: number;
  modelLoads: number;
  modelLoadAttempts: number;
  /** Duration of the most recent successful initialization. */
  modelLoadMs: number | null;
  lastUsedAt: number | null;
}

/**
 * One lazily loaded embedding model shared by every root in a daemon.
 * Initialization is coalesced, failed loads are retryable, and disposal never
 * races a request holding a lease.
 */
export class ModelPool {
  private readonly factory: EmbedderFactory;
  private readonly idleMs: number;
  private readonly now: () => number;
  private embedder: Embedder | null = null;
  private model: string | null = null;
  private residentKey: string | null = null;
  private loadingModel: string | null = null;
  private loadingKey: string | null = null;
  private loadPromise: Promise<Embedder> | null = null;
  private disposePromise: Promise<void> | null = null;
  private idleTimer: NodeJS.Timeout | null = null;
  private activeRefs = 0;
  private pendingAcquires = 0;
  private readonly idleWaiters = new Set<() => void>();
  private lastUsedAt: number | null = null;
  private modelLoads = 0;
  private modelLoadAttempts = 0;
  private modelLoadMs: number | null = null;
  private closing = false;
  private closePromise: Promise<void> | null = null;
  private resolveClose: (() => void) | null = null;
  private finishingClose = false;

  constructor(options: ModelPoolOptions = {}) {
    this.factory = options.factory ?? createTransformersEmbedder;
    this.now = options.now ?? Date.now;
    this.idleMs = options.idleMs ?? nonNegativeMs(
      options.env?.ACE_DAEMON_MODEL_IDLE_MS ?? process.env.ACE_DAEMON_MODEL_IDLE_MS,
      DEFAULT_MODEL_IDLE_MS
    );
  }

  async acquire(model: string, options: EmbedderOptions): Promise<ModelLease> {
    if (this.closing) throw new Error("Embedding model pool is closing");
    this.pendingAcquires++;
    try {
      return await this.acquireInternal(model, options);
    } finally {
      this.pendingAcquires--;
      if (this.closing && this.pendingAcquires === 0 && this.activeRefs === 0) {
        void this.finishClose();
      }
    }
  }

  private async acquireInternal(model: string, options: EmbedderOptions): Promise<ModelLease> {
    const key = this.configurationKey(model, options);
    this.clearIdleTimer();
    if (this.disposePromise) await this.disposePromise;

    if (this.embedder && this.residentKey !== key) {
      if (this.activeRefs > 0) {
        await this.waitForNoRefs();
        return this.acquireInternal(model, options);
      }
      await this.unload();
      // Another awakened waiter may have completed the same disposal and
      // started loading its own configuration before this continuation ran.
      // Re-evaluate resident/loading state instead of using that model.
      return this.acquireInternal(model, options);
    }

    let embedder = this.embedder;
    if (!embedder) {
      if (this.loadPromise && this.loadingKey !== key) {
        try { await this.loadPromise; } catch { /* the requested load retries below */ }
        return this.acquireInternal(model, options);
      }
      if (!this.loadPromise) {
        const started = this.now();
        this.loadingModel = model;
        this.loadingKey = key;
        this.modelLoadAttempts++;
        this.loadPromise = this.factory(model, options).then((loaded) => {
          this.embedder = loaded;
          this.model = model;
          this.residentKey = key;
          this.modelLoads++;
          this.modelLoadMs = Math.max(0, this.now() - started);
          return loaded;
        }).finally(() => {
          this.loadPromise = null;
          this.loadingModel = null;
          this.loadingKey = null;
        });
      }
      embedder = await this.loadPromise;
    }

    this.activeRefs++;
    this.lastUsedAt = this.now();
    let released = false;
    return {
      embedder,
      release: () => {
        if (released) return;
        released = true;
        this.activeRefs--;
        this.lastUsedAt = this.now();
        if (this.activeRefs === 0) {
          this.wakeIdleWaiters();
          if (this.closing) {
            if (this.pendingAcquires === 0) void this.finishClose();
          }
          else this.scheduleIdleUnload();
        }
      },
    };
  }

  status(): ModelPoolStatus {
    return {
      modelLoaded: this.embedder !== null,
      model: this.model ?? this.loadingModel,
      activeRefs: this.activeRefs,
      modelLoads: this.modelLoads,
      modelLoadAttempts: this.modelLoadAttempts,
      modelLoadMs: this.modelLoadMs,
      lastUsedAt: this.lastUsedAt,
    };
  }

  /** Dispose an idle model once its configured inactivity window has elapsed. */
  async sweep(now = this.now()): Promise<boolean> {
    if (!this.embedder || this.activeRefs > 0 || this.lastUsedAt === null) return false;
    if (now - this.lastUsedAt < this.idleMs) {
      this.scheduleIdleUnload();
      return false;
    }
    await this.unload();
    return true;
  }

  /** Stop timers and dispose after the final lease is released. */
  close(): Promise<void> {
    if (this.closePromise) return this.closePromise;
    this.closing = true;
    this.clearIdleTimer();
    this.closePromise = new Promise<void>((resolve) => { this.resolveClose = resolve; });
    if (this.activeRefs === 0 && this.pendingAcquires === 0) void this.finishClose();
    return this.closePromise;
  }

  private scheduleIdleUnload(): void {
    this.clearIdleTimer();
    if (!this.embedder) return;
    const elapsed = this.lastUsedAt === null ? 0 : this.now() - this.lastUsedAt;
    const delay = Math.max(0, this.idleMs - elapsed);
    this.idleTimer = setTimeout(() => { void this.sweep().catch(() => {}); }, delay);
    this.idleTimer.unref?.();
  }

  private clearIdleTimer(): void {
    if (this.idleTimer) clearTimeout(this.idleTimer);
    this.idleTimer = null;
  }

  private waitForNoRefs(): Promise<void> {
    if (this.activeRefs === 0) return Promise.resolve();
    return new Promise<void>((resolve) => { this.idleWaiters.add(resolve); });
  }

  private configurationKey(model: string, options: EmbedderOptions): string {
    return JSON.stringify([
      model,
      options.env?.ACE_EMBEDDER ?? "",
      options.modelCacheDir ?? defaultModelCacheDir(options.env),
    ]);
  }

  private wakeIdleWaiters(): void {
    const waiters = [...this.idleWaiters];
    this.idleWaiters.clear();
    for (const resolve of waiters) resolve();
  }

  private async unload(): Promise<void> {
    if (this.disposePromise) return this.disposePromise;
    const current = this.embedder;
    if (!current || this.activeRefs > 0) return;
    this.embedder = null;
    this.model = null;
    this.residentKey = null;
    this.clearIdleTimer();
    this.disposePromise = current.dispose().finally(() => { this.disposePromise = null; });
    return this.disposePromise;
  }

  private async finishClose(): Promise<void> {
    if (this.finishingClose) return;
    this.finishingClose = true;
    try {
      if (this.loadPromise) {
        try { await this.loadPromise; } catch { /* a failed load owns nothing */ }
      }
      await this.unload();
    } finally {
      this.resolveClose?.();
      this.resolveClose = null;
      this.finishingClose = false;
    }
  }
}
