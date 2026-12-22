/** How long Claude's prompt cache is asked to live. A 5-minute write costs 1.25 times the input
 * price, a 1-hour one twice; past its life the whole context is written again. A session starts at
 * 5 minutes. The first message that comes after a longer pause finds the cache gone whatever we do:
 * the session then goes on at 1 hour, since its user pauses. Never sooner: a change of lifetime
 * writes the whole context again. Replayed on 586 real sessions (22/12/2026), this costs 3,231 $,
 * against 4,284 $ at 5 minutes and 3,283 $ at 1 hour. */
export const CACHE_TTL_ENV = 'CLAUDE_CODE_PROMPT_CACHE_TTL'
export const SHORT_LIFE_MS = 5 * 60_000

const ANSWERS = new Set(['assistant', 'stream_event', 'result'])

export class CacheLifetime {
  private long: boolean
  private last: number | undefined
  /** `fixed`: the lifetime the machine's setting imposes, never changed. `resumed`: the session
   * comes back in a new process, whose last answer is not known here and is old as a rule. */
  constructor(private readonly fixed: string | undefined, resumed: boolean) { this.long = resumed }
  /** The environment Claude Code starts with. */
  env(): Record<string, string> { return { [CACHE_TTL_ENV]: this.fixed || (this.long ? '1h' : '5m') } }
  /** Claude Code sent `event` at `now`: an answer's, its cache was read or written just before.
   * A status or a rate limit says nothing of the cache. */
  heard(event: { type: string }, now: number) { if (ANSWERS.has(event.type)) this.last = now }
  /** A message leaves at `now`: the environment to change before it, if any. */
  message(now: number): Record<string, string> | undefined {
    if (this.fixed || this.long || this.last === undefined || now - this.last <= SHORT_LIFE_MS) return undefined
    this.long = true
    return this.env()
  }
  /** Claude Code refused that environment: the next pause asks again. */
  refused() { this.long = false }
}
