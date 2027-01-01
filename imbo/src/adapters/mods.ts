// Imbo's part in this window: its person sees what the session runs on in
// the Imbo apps and changes it from there. Nothing outside can call a
// plugin, so a helper, `imbo hook <tool> attend`, prints what is wanted, a
// line each, and `runs-on` takes back how it went.
//
// The tool also keeps a change for new sessions. These are for this one
// alone, so `keep` notes the settings and `put-back` puts them back.
import type { Register } from 'claude-code'

const imbo = (event: string): string[] => __IMBO__

/** A `set` without a model or an effort: only say what it runs on. */
type Errand = { op: string; id: string; model?: string; effort?: string }
type Row = { role: string; text: string; uuid?: string }

/** What was last said of it. */
let said: { model?: string; effort?: string } = {}
/** The model that effort is of, as the session names it: a turn may name it another way. */
let under: string | undefined
let saying: Promise<unknown> = Promise.resolve()
let hasHelper = false
/** Whether a turn is under way. */
let busy = false
/** An effort the command hasn't set yet: a turn that begins meanwhile asks for it by itself. */
let held: string | undefined
/** That one, in the turn under way. */
let over: string | undefined
let setting: Promise<unknown> = Promise.resolve()
/** Whether the command was given and hasn't run. */
let isQueued = false
/** Tries again with what a turn held up, now that it has ended. */
let again = () => {}
/** The effort a command set last: it goes along to another model, one that model or the settings brought doesn't. */
let mine: string | undefined
/** The last row `look` saw: its ID, or where it was. */
let seen: string | number | undefined
/** The settings as `keep` found them. */
let was: string | undefined

/** One after another, so the last word is the last one heard. */
function say($: any, says: Record<string, unknown>) {
  // CodeBuddy Code has the command too, but not whether it is free for it.
  const stdin = JSON.stringify({ compacts: imbo('')[2] === 'claude-code', ...says })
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

/** Its person may have set another in the window since. */
async function recall($: any) {
  const level = held
  if ((await look($).catch(() => {})) && held === level) held = undefined
}

/** Whether a command given now runs now. */
async function isFree($: any): Promise<boolean> {
  // CodeBuddy Code doesn't wait for a turn to end.
  if (imbo('')[2] !== 'claude-code') return true
  // Something open in the window holds it up too; an older Claude Code doesn't say.
  const info = await (async () => $.session.info())().catch(() => undefined)
  const status = info?.state?.status
  if (busy || status === 'waiting') return false
  if (status !== 'busy') return true
  // An agent in the background doesn't; compacting, or a shell command its person gave, does.
  const agents: any[] = await (async () => $.agent.list())().catch(() => [])
  return agents.some(a => a.status === 'running')
}

/**
 * Has the command set what is held up, unless it would have to wait: given in a turn, it runs after all that
 * is queued, whatever the settings are by then, and is gone once its person stops the turn. After a stop none
 * is taken until somebody writes. With settings that can't be kept it stays held up.
 */
async function setHeld($: any) {
  const level = held
  if (level === undefined || !(await isFree($))) return
  let hasToWait = false
  await keeping($, async () => {
    // A turn may have begun while another window had the settings.
    if (!(await isFree($))) return (hasToWait = true)
    isQueued = true
    await $.command.run({ command: 'effort', args: level }).then(
      () => (mine = level),
      () => (hasToWait = true),
    )
    isQueued = false
  })
  if (hasToWait) return
  if (held === level) held = undefined
  // A limit in the settings, or a variable that goes before them.
  const other = await look($).catch(() => {})
  if (other) throw new Error(other.split(/ \(| — /)[0])
}

async function setEffort($: any, effort: string) {
  const before = held
  held = effort
  mine = undefined
  const set = setting.then(() => setHeld($))
  setting = set.catch(() => {})
  try {
    await Promise.race([set, $.clock.sleep(2000)])
  } catch (e) {
    // Its person hears that it isn't set.
    if (held === effort) held = before
    throw e
  }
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
    await recall($)
    if (model) await setModel($, model)
    if (effort && !(model && effort === (held ?? mine))) await setEffort($, effort)
    // A turn goes on as it began.
    await tell($, effort, { id, later: !!effort && busy && held !== undefined && held !== over })
  } catch (e: any) {
    await tell($, undefined, { id, error: String(e?.message ?? e) })
  }
}

/** What its person does with `/compact`. */
async function compact($: any, { id }: Errand) {
  try {
    if (!(await isFree($))) return await tell($, undefined, { id, later: true })
    const { skip } = await $.session.compact()
    await tell($, undefined, { id, error: skip })
  } catch (e: any) {
    // What the tool said comes after the name of the call.
    const error = String(e?.message ?? e).replace(/^.*?\$\.session\.compact: /, '')
    await tell($, undefined, { id, error })
  }
}

async function help($: any) {
  if (hasHelper) return
  hasHelper = true
  again = async () => {
    // What is queued goes on right then.
    await $.clock.sleep(500)
    setting = setting.then(() => recall($)).then(() => setHeld($)).catch(() => {})
  }
  try {
    let rest = ''
    for await (const { stream, text } of $.process.spawn({ argv: imbo('attend') })) {
      if (stream !== 'stdout') continue
      const lines = (rest + text).split('\n')
      rest = lines.pop()!
      for (const line of lines) {
        const errand: Errand = JSON.parse(line)
        // It takes a while, and what else is wanted meanwhile needn't wait.
        if (errand.op === 'compact') void compact($, errand)
        else await change($, errand)
      }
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
    busy = true
    if (e.index === 0) {
      if (held !== undefined) await recall($)
      over = held
    }
    const effort = held ?? (typeof e.effort === 'string' ? e.effort : undefined)
    if (held === undefined && effort !== mine) mine = undefined
    if (e.model !== said.model || effort !== said.effort) {
      say($, (said = { model: e.model, effort }))
      under = await modelOf($)
    }
    const did = yield* next(over && e.effort !== undefined ? { ...e, effort: over as any } : e)
    // The command comes right after this turn: it began first.
    if (isQueued && !did.toolUses.length) await settings($, 'keep').catch(() => {})
    return did
  })
  on('turn.complete', ($, e, next) => {
    if (e.agentId === undefined) {
      busy = false
      if (held !== undefined) again()
    }
    return next(e)
  })
}
