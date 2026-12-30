// Imbo's part in this window: its person sees what the session runs on in
// the Imbo apps and changes it from there. Nothing outside can call a
// plugin, so a helper, `imbo hook <tool> attend`, prints what is wanted, a
// line each, and `runs-on` takes back how it went.
//
// The tool also keeps a change for new sessions. These are for this one
// alone, so `keep` notes the settings and `put-back` puts them back.
import type { Register } from 'claude-code'

const imbo = (event: string): string[] => __IMBO__

/** Without a model or an effort: only say what it runs on. */
type Errand = { id: string; model?: string; effort?: string }
type Row = { role: string; text: string; uuid?: string }

/** What was last said of it. */
let said: { model?: string; effort?: string } = {}
/** The model that effort is of, as the session names it: a turn may name it another way. */
let under: string | undefined
let saying: Promise<unknown> = Promise.resolve()
let hasHelper = false
/** An effort the turn under way holds up. */
let held: string | undefined
/** That one, in a turn that began since: what is queued goes before the command. */
let over: string | undefined
let setting: Promise<void> | undefined
/** The effort a command set last: it goes along to another model, one that model or the settings brought doesn't. */
let mine: string | undefined
/** The last row `look` saw: its ID, or where it was. */
let seen: string | number | undefined
/** The settings as `keep` found them. */
let was: string | undefined

/** One after another, so the last word is the last one heard. */
function say($: any, says: Record<string, unknown>) {
  const stdin = JSON.stringify(says)
  saying = saying.then(() => $.process.run(imbo('runs-on'), { stdin })).catch(() => {})
}

async function settings($: any, event: 'keep' | 'put-back') {
  const { stdout } = await $.process.run(imbo(event), { stdin: JSON.stringify({ was }) })
  const { error, ...answer } = JSON.parse(stdout)
  was = answer.was ?? was
  if (error) throw new Error(error)
}

async function keeping($: any, act: () => Promise<any>) {
  await settings($, 'keep')
  try {
    return await act()
  } finally {
    await settings($, 'put-back')
  }
}

async function setModel($: any, model: string) {
  const { deny } = await keeping($, () => $.config.set({ key: 'model', value: model }))
  if (deny) throw new Error(deny)
}

const modelOf = ($: any): Promise<string | undefined> => $.session.model().catch(() => undefined)

/** How `/effort` and `/model` word how hard it thinks from then on. */
const EFFORT =
  /^(?:Set effort level to |Effort '.* set to '|Effort level set to |Set model to .* with `|CLAUDE_CODE_EFFORT_LEVEL=)(\w+)/

/**
 * What the commands since the last answer left it at, its person's own in the window too, by the row each
 * leaves: with a hook on `command.run`, Claude Code writes queued messages to its transcript without their words.
 * Answers with the words of the last there was.
 */
async function look($: any): Promise<string | undefined> {
  // An older Claude Code gives all or nothing.
  const rows: Row[] = await $.session.messages({ last: 40 }).catch(() => $.session.messages())
  const from = rows.findLastIndex((r, i) => r.role === 'assistant' || (r.uuid ?? i) === seen)
  seen = rows.at(-1)?.uuid ?? rows.length - 1
  const words = rows.slice(from + 1).map(r => /^<local-command-stdout>(.*)/.exec(r.text)?.[1] ?? '')
  const at = words.findLastIndex(w => EFFORT.test(w))
  const effort = EFFORT.exec(words[at] ?? '')?.[1]
  if (!effort || effort === mine) return
  mine = effort
  // A model picked after that may not think that hard.
  if (!words.slice(at + 1).some(w => w.startsWith('Set model to '))) {
    under = await modelOf($)
    say($, (said = { model: under, effort: effort === 'auto' ? undefined : effort }))
  }
  return words[at]
}

/** Whether it thinks that hard by now: the command waits for the turn to end. */
async function setEffort($: any, effort: string): Promise<boolean> {
  held = effort
  setting ??= (async () => {
    try {
      for (let level; held !== level; ) {
        level = held!
        await keeping($, () => $.command.run({ command: 'effort', args: level }))
        mine = level
        // A limit in the settings, or a variable that goes before them.
        const other = await look($).catch(() => {})
        if (other) throw new Error(other.split(/ \(| — /)[0])
      }
    } finally {
      held = setting = undefined
    }
  })()
  const isSet = await Promise.race([setting.then(() => true), $.clock.sleep(700).then(() => false)])
  // Other windows have their turn until this one's ends.
  if (!isSet) void settings($, 'put-back').catch(() => {})
  return isSet
}

/** Without an effort it is what it was, as long as the model is. */
async function tell($: any, effort?: string, more?: Record<string, unknown>) {
  const model = await modelOf($)
  said = { model, effort: effort ?? (model === under ? (held ?? said.effort) : undefined) }
  under = model
  say($, { ...said, ...more })
}

async function change($: any, { id, model, effort }: Errand) {
  try {
    await look($).catch(() => {})
    if (model) await setModel($, model)
    const isSet = !effort || (!!model && effort === mine) || (await setEffort($, effort))
    await tell($, effort, { id, later: !isSet })
  } catch (e: any) {
    await tell($, undefined, { id, error: String(e?.message ?? e) })
  }
}

async function help($: any) {
  if (hasHelper) return
  hasHelper = true
  try {
    let rest = ''
    for await (const { stream, text } of $.process.spawn({ argv: imbo('attend') })) {
      if (stream !== 'stdout') continue
      const lines = (rest + text).split('\n')
      rest = lines.pop()!
      for (const line of lines) await change($, JSON.parse(line))
    }
    hasHelper = false
  } catch {
    // Imbo is gone from this computer.
  }
}

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    const started = await next(e)
    if (e.isInteractive) void help($)
    return started
  })
  on('turn.step', async function* ($, e, next) {
    if (e.agentId !== undefined || !hasHelper) return yield* next(e)
    if (e.index === 0) over = held
    const effort = held ?? (typeof e.effort === 'string' ? e.effort : undefined)
    if (held === undefined && effort !== mine) mine = undefined
    if (e.model !== said.model || effort !== said.effort) {
      say($, (said = { model: e.model, effort }))
      under = await modelOf($)
    }
    return yield* next(over && e.effort !== undefined ? { ...e, effort: over as any } : e)
  })
  on('turn.complete', async ($, e, next) => {
    // What is held up comes next.
    if (held !== undefined && e.agentId === undefined) await settings($, 'keep').catch(() => {})
    return next(e)
  })
}
