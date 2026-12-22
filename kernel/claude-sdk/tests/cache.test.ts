import { expect, test } from 'bun:test'
import { CACHE_TTL_ENV, CacheLifetime, SHORT_LIFE_MS } from '../src/cache'

const ttl = (env: Record<string, string> | undefined) => env?.[CACHE_TTL_ENV]

const answer = { type: 'result' }

test('the cache lives five minutes until a pause has lost it, then an hour', () => {
  const cache = new CacheLifetime(undefined, false)
  expect(ttl(cache.env())).toBe('5m')
  expect(cache.message(0)).toBeUndefined()
  cache.heard(answer, 1_000)
  expect(cache.message(1_000 + SHORT_LIFE_MS)).toBeUndefined()
  expect(ttl(cache.message(1_001 + SHORT_LIFE_MS))).toBe('1h')
  // Said once: another change would write the whole context again.
  cache.heard(answer, 2_000 + SHORT_LIFE_MS)
  expect(cache.message(9 * SHORT_LIFE_MS)).toBeUndefined()
  expect(ttl(cache.env())).toBe('1h')
})

test('a resumed session starts at an hour and a machine setting is never changed', () => {
  expect(ttl(new CacheLifetime(undefined, true).env())).toBe('1h')
  const fixed = new CacheLifetime('5m', true)
  fixed.heard(answer, 0)
  expect(fixed.message(10 * SHORT_LIFE_MS)).toBeUndefined()
  expect(ttl(fixed.env())).toBe('5m')
})

test('a status between two messages hides no pause, and a refused change is asked again', () => {
  const cache = new CacheLifetime(undefined, false)
  cache.heard({ type: 'assistant' }, 0)
  cache.heard({ type: 'system' }, SHORT_LIFE_MS - 1)
  cache.heard({ type: 'rate_limit_event' }, SHORT_LIFE_MS - 1)
  expect(ttl(cache.message(SHORT_LIFE_MS + 1))).toBe('1h')
  cache.refused()
  expect(ttl(cache.env())).toBe('5m')
  cache.heard(answer, SHORT_LIFE_MS + 2)
  expect(cache.message(SHORT_LIFE_MS + 3)).toBeUndefined()
  expect(ttl(cache.message(3 * SHORT_LIFE_MS))).toBe('1h')
})
