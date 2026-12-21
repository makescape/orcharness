// Renders Bloub (https://github.com/jeremy-prt/bloub, MIT) at rest into `assets/bloub.bin`, the
// frames orcli draws on its opening screen.
//
//   git clone https://github.com/jeremy-prt/bloub /tmp/bloub
//   git -C /tmp/bloub checkout b4bb3c1b5f93c7b87a2e8d620f667c4093d97749
//   bun tools/bloub/render.ts /tmp/bloub
//
// The frames come from Bloub's own engine on its `idle` state, the round body with its eyes:
// the head turned to each look of a grid (yaw then pitch, in degrees), its eyes open, half shut
// and shut. Each is drawn on a 24 x 24 pixel grid as `BloubBot.vue` draws the body: the eyes
// are holes cut out of it, at least a third of a pixel making one.
//
// The file holds two sets of frames, for a dark terminal (a cream body, as Bloub's own icon in
// a dark theme) then for a light one (its ink body); in each, look after look, the three lids.
// A frame is 24 rows of 24 pixels, each a big-endian RGB565 value; 0 is an empty pixel, where
// the terminal shows.
const [bloub] = process.argv.slice(2)
if (!bloub) throw new Error('usage: bun tools/bloub/render.ts <bloub checkout>')
const { BotEngine } = await import(`${bloub}/src/bot/engine.ts`)

const SIZE = 24
const YAWS = [-30, -20, -10, 0, 10, 20, 30]
const PITCHES = [-10, 0, 10, 20, 30]
// How long before the sample a forced blink started: open, half shut, shut (`engine.ts`).
const LIDS = [10, 0.05, 0.1]
const SAMPLES = 6 // per pixel side
// Half the square that holds the body, in the engine's units: a radius of 100 is 11 pixels, so
// the outline has no lone pixel sticking out at its top, bottom and sides.
const HALF = 109
const BODIES = ['#f9f9f9', '#0a0a0c']
// Before the first blink of Bloub's own schedule (1.4 s), so only the forced one shows.
const AT = 1

const numbers = (d: string) => (d.match(/-?\d+(\.\d+)?/g) ?? []).map(Number)
const rgb = (hex: string) => [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16))

/** The body's closed cubic path, flattened. */
function polygon(d: string) {
  const n = numbers(d)
  const points = [[n[0]!, n[1]!]]
  let [px, py] = [n[0]!, n[1]!]
  for (let at = 2; at + 5 < n.length; at += 6) {
    const [c1x, c1y, c2x, c2y, x, y] = n.slice(at, at + 6) as number[]
    for (let step = 1; step <= 12; step++) {
      const t = step / 12
      const u = 1 - t
      points.push([
        u * u * u * px + 3 * u * u * t * c1x + 3 * u * t * t * c2x + t * t * t * x,
        u * u * u * py + 3 * u * u * t * c1y + 3 * u * t * t * c2y + t * t * t * y
      ])
    }
    ;[px, py] = [x, y]
  }
  return points
}

function inside(points: number[][], x: number, y: number) {
  let crossed = false
  for (let i = 0, j = points.length - 1; i < points.length; j = i++) {
    const [xi, yi] = points[i]!
    const [xj, yj] = points[j]!
    if (yi! > y !== yj! > y && x < ((xj! - xi!) * (y - yi!)) / (yj! - yi!) + xi!) crossed = !crossed
  }
  return crossed
}

/** Whether (x, y) falls in an eye: a capsule (`capsulePath`) under its matrix. */
function inEye(eye: { d: string; matrix: string }, x: number, y: number) {
  const [a, b, c, d, e, f] = numbers(eye.matrix) as number[]
  const n = numbers(eye.d)
  const radius = n[2]!
  const [halfW, halfH] = [Math.abs(n[0]!), Math.abs(n[1]!) + radius]
  const det = a! * d! - b! * c!
  if (Math.abs(det) < 1e-9) return false
  const lx = (d! * (x - e!) - c! * (y - f!)) / det
  const ly = (-b! * (x - e!) + a! * (y - f!)) / det
  const qx = Math.max(Math.abs(lx) - (halfW - radius), 0)
  const qy = Math.max(Math.abs(ly) - (halfH - radius), 0)
  return qx * qx + qy * qy <= radius * radius
}

const frames = []
for (const pitch of PITCHES) {
  for (const yaw of YAWS) {
    for (const lid of LIDS) {
      const engine = new BotEngine(100, 'idle')
      engine.setLook({ yaw, pitch, mix: 1, spin: 0, wander: 0 }, -100)
      ;(engine as any).blinkAt = AT - lid
      frames.push(engine.sample(AT))
    }
  }
}

const unit = (2 * HALF) / SIZE
const out = new DataView(new ArrayBuffer(BODIES.length * frames.length * SIZE * SIZE * 2))
let offset = 0
for (const colour of BODIES.map(rgb)) {
  for (const frame of frames) {
    const outline = polygon(frame.bodyPath)
    for (let py = 0; py < SIZE; py++) {
      for (let px = 0; px < SIZE; px++) {
        let [body, eyes] = [0, 0]
        for (let sy = 0; sy < SAMPLES; sy++) {
          for (let sx = 0; sx < SAMPLES; sx++) {
            const x = -HALF + (px + (sx + 0.5) / SAMPLES) * unit
            const y = -HALF + (py + (sy + 0.5) / SAMPLES) * unit
            if (inside(outline, x, y)) body++
            if (frame.eyes.some((e: any) => e.alpha > 0.5 && inEye(e, x, y))) eyes++
          }
        }
        const [r, g, b] = colour as [number, number, number]
        // An eye is about two pixels wide: a pixel a third covered is already eye, or it thins
        // to one pixel and less when the head turns.
        const filled = body * 2 >= SAMPLES * SAMPLES && eyes * 3 < SAMPLES * SAMPLES
        const value = filled ? ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3) || 1 : 0
        out.setUint16(offset, value)
        offset += 2
      }
    }
  }
}
await Bun.write(new URL('../../assets/bloub.bin', import.meta.url), out)
