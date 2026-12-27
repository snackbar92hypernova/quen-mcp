//! `run_plan` (the runner design's phase 5): a plan of quen's own tool calls, every step checked against its tool's
//! schema before any runs, then run in order on the session thread as one call. A plan does what a test session's agent
//! does without the client's prompt (the owner's Q7), never a launch, a save, a hand-over, a cleanup or a memory patch;
//! focus only to the client, at its end. A notice step puts the agent's text on quen's line in the game, so the user
//! watching it knows which state is on screen (an eye test of timed game_asi flips). Its setup steps that succeed are
//! noted for `session_launch again`; its teardown runs on every way out once a step ran. The plan (canonical JSON) and
//! the result are files in the session's capture folder, each with a captures row (Q14). A/B comparisons are `measure_ab`
//! steps: its windows, restore and rows as they are.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, Prefix};
use std::time::{Duration, Instant, SystemTime};

use quen_core::input::{Event, GAP_MS, GRAVE, HOLD_MS};
use quen_core::journal::sha256_hex;
use quen_core::ledger::Capture;
use serde_json::{Map, Value, json};

use crate::game::{self, Ctx, Fields, ctx, flag};
use crate::hands::Hands;
use crate::session::{self, Call, Done, Session};
use crate::{doctor, measure, status, win};

/// The tools a step may call: what a test session's agent calls without the client's prompt (the owner's Q7), sweeps
/// aside. Never a launch, a save, a hand-over, a cleanup, a memory patch or a ledger write; focus only to the client, as
/// the last of the steps or in the teardown ([`parse`]).
const TOOLS: [&str; 31] = [
    "game_console",
    "game_exec",
    "game_cvar",
    "game_asi",
    "game_keys",
    "game_teleport",
    "game_place",
    "game_settime",
    "game_weather",
    "game_photo",
    "game_camera",
    "game_freecam",
    "game_frame",
    "game_screenshot",
    "game_load",
    "game_items",
    "game_pause",
    "game_scriptlog",
    "game_listsaves",
    "world_get",
    "world_actors",
    "world_frame",
    "world_ground",
    "world_ray",
    "world_nav",
    "world_map",
    "measure_trace",
    "measure_presentmon",
    "measure_ab",
    "measure_image",
    "focus",
];
/// A plan's estimate cap by default and at most, and the estimate over which it runs only as a job (the owner's Q8).
const MAX_S: f64 = 600.0;
const MAX_S_CAP: f64 = 3600.0;
const JOB_S: f64 = 300.0;
/// The longest `wait` step, and the most steps in a plan.
const WAIT_MAX_S: f64 = 600.0;
const MAX_STEPS: usize = 200;
/// The largest `plan_file`, in bytes.
const FILE_MAX: u64 = 1 << 20;
/// What a step's tool takes, in seconds, for the estimate: a read is 0.02-0.04 s quen-side (boot 175), a game_frame side
/// 0.75-0.86 s with its 250 ms settle (boot 190), a load 33.84 s (boot 191's setup), a screenshot under 1 s (inside
/// those sides); any other verb one channel round trip and its checks, or an ASI export's call (boot 264's journal: three
/// within 1 s).
// ponytail: per-tool constants from single boots; replace with each tool's median once plans have run.
const READ_S: f64 = 0.05;
const SIDE_S: f64 = 0.55;
const LOAD_S: f64 = 34.0;
const SCREENSHOT_S: f64 = 1.0;
const VERB_S: f64 = 0.2;
/// A world_map step: per verb, and once (its files and maths).
// ponytail: the design's guesses until a live map is timed; replace with the tool's median once plans have run it.
const MAP_VERB_S: f64 = 0.03;
const MAP_S: f64 = 0.3;
/// A measure_image metric, per capture and crop: 0.03-1.35 s each on a synthetic 4K frame, a file's decode 0.05-0.11 s
/// (release build).
// ponytail: one timing of synthetic frames; replace with the tool's median once plans have run it.
const IMAGE_S: f64 = 1.5;
/// What a step result's table row keeps of a text field (the whole is in the result file).
const TEXT_MAX: usize = 200;

pub fn tool() -> Value {
    json!({
        "name": "run_plan",
        "description": "Run quen's tool calls as one call (quen_guide: run_plan). plan: JSON text or object \
            {tag, setup, steps, teardown, max_s}; each step {\"<tool>\": {its arguments, no token}}, \
            {\"wait\": seconds} or {\"notice\": text} (shown until the next one; at most 64 bytes). Tools: \
            the game_, world_ and measure_ tools the client doesn't prompt for, and focus to client last in steps \
            or in teardown; no launch, save, hand-over, cleanup or memory patch. \
            session_launch again replays setup steps that succeed. A step not ok ends the run (aborted); teardown \
            then runs, also after a cancel. A free camera it turned on goes off. estimate_s: fade waits left out; \
            refused over max_s (default 600, at most 3600), and over 300 unless wait: false. check: checks, \
            estimate only. Files with captures rows: <tag>-plan.json, <tag>-result.json (each step's envelope). \
            Rows: start_s (from started), at (UTC); brief: only those not ok. Refused, nothing run: a bad plan or \
            step, a tag taken; unless check (then run_refused), the user's controls, a play session.",
        "inputSchema": game::schema(json!({
            "plan": {"type": "string", "description": "the plan: JSON text of {tag, setup, steps, teardown, max_s}; this or plan_file"},
            "plan_file": {"type": "string", "description": "instead of plan: the absolute path, on a local drive, of a file holding the same JSON (UTF-8, at most 1 MiB)"},
            "check": {"type": "boolean", "description": "true: check and estimate only, run nothing; also with the user's controls and in a play session"},
            "brief": {"type": "boolean", "description": "true: steps and teardown list only the rows not ok; the result file has every step"},
        }), &[]),
    })
}

/// One step: its tool (or `wait`), arguments and estimate.
struct Step {
    tool: String,
    args: Value,
    est: f64,
}

/// A checked plan: its tag, its phases in order, its cap, and its canonical JSON.
struct Plan {
    tag: String,
    phases: [(&'static str, Vec<Step>); 3],
    max_s: f64,
    canonical: String,
}

impl Plan {
    /// The steps' estimates, and what is left of the plan's measuring line's [`status::MEASURING_SHOWN`] at its first
    /// capture or window, after the game's answer that it is up (one [`status::CONFIRM_EVERY`]).
    fn estimate(&self) -> f64 {
        let steps = || self.phases.iter().flat_map(|(_, s)| s);
        let hides = |s: &Step| {
            status::captures(&s.tool) && (s.tool != "game_frame" || s.args.get("tag").is_some())
        };
        let shown = steps().position(hides).map_or(0.0, |first| {
            let before: f64 = steps().take(first).map(|s| s.est).sum();
            status::CONFIRM_EVERY.as_secs_f64()
                + (status::MEASURING_SHOWN.as_secs_f64() - before).max(0.0)
        });
        steps().map(|s| s.est).sum::<f64>() + shown
    }
}

/// The plan in `args`, checked ([`parse`]): `plan`, or the text of `plan_file`, whose refusals name its path.
fn given(args: &Value, schemas: &Value, exec: bool) -> Result<Plan, String> {
    let path = match (args.get("plan"), args.get("plan_file")) {
        (Some(plan), None) => return parse(plan, schemas, exec),
        (None, Some(path)) => path.as_str().ok_or("plan_file must be a string: a path")?,
        _ => return Err("give exactly one of plan and plan_file".into()),
    };
    read(Path::new(path))
        .and_then(|text| parse(&json!(text), schemas, exec))
        .map_err(|why| format!("plan_file {path}: {why}"))
}

/// A `plan_file`'s text, without its BOM (PowerShell 5.1 writes one), or why not, never quoting it. Nothing off this PC
/// is opened: a share's server would be sent the user's Windows credentials.
// ponytail: a folder on the way that is a symlink to a share is followed; resolve the path link by link if that matters.
fn read(path: &Path) -> Result<String, String> {
    let local = match path.components().next() {
        Some(Component::Prefix(p)) => {
            matches!(p.kind(), Prefix::Disk(letter) if !win::network_drive(letter))
        }
        _ => false,
    };
    if !local || !path.is_absolute() {
        return Err("not an absolute path on a local drive, like C:\\plans\\a.json".into());
    }
    // The link itself, not where it leads.
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a file (a folder or a link)".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(FILE_MAX + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > FILE_MAX {
        return Err(format!("over {FILE_MAX} bytes"));
    }
    let text = String::from_utf8(bytes).map_err(|_| "not UTF-8 text")?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

/// The plan in `v` (JSON text or an object), each step checked against its tool's schema in `schemas` (mcp.rs's
/// tools) and estimated; `exec`: console lines go as exec verbs (measure_ab's).
fn parse(v: &Value, schemas: &Value, exec: bool) -> Result<Plan, String> {
    let plan = match v {
        Value::String(text) => serde_json::from_str(text).map_err(|e| format!("plan: {e}"))?,
        Value::Object(_) => v.clone(),
        _ => return Err("plan must be JSON text of {tag, setup, steps, teardown, max_s}".into()),
    };
    let map = plan.as_object().ok_or("plan must be an object")?;
    let tag = plan["tag"].as_str().filter(|t| {
        (1..=40).contains(&t.len())
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
    });
    let tag = tag
        .ok_or("plan: tag is 1-40 letters, digits, _ and -")?
        .to_string();
    // After the tag: of a plan_file that is no plan, no key is quoted.
    let keys = ["tag", "setup", "steps", "teardown", "max_s"];
    if let Some(key) = map.keys().find(|k| !keys.contains(&k.as_str())) {
        return Err(format!("plan: unknown key {key:?} (it takes {keys:?})"));
    }
    let max_s = match plan.get("max_s") {
        None => MAX_S,
        Some(v) => v
            .as_f64()
            .filter(|s| *s > 0.0 && *s <= MAX_S_CAP)
            .ok_or(format!(
                "plan: max_s is seconds above 0, at most {MAX_S_CAP}"
            ))?,
    };
    let mut phases = [
        ("setup", Vec::new()),
        ("steps", Vec::new()),
        ("teardown", Vec::new()),
    ];
    let mut tags = Vec::new();
    for (phase, steps) in &mut phases {
        let Some(list) = plan.get(*phase) else {
            continue;
        };
        let list = list
            .as_array()
            .ok_or(format!("plan: {phase} is an array of steps"))?;
        for (i, v) in list.iter().enumerate() {
            let at = format!("{phase} step {}", i + 1);
            let step = step(v, schemas, exec).map_err(|why| format!("{at}: {why}"))?;
            if *phase == "teardown" && matches!(step.tool.as_str(), "wait" | "notice") {
                return Err(format!(
                    "{at}: no {} in teardown (it runs after a cancel too)",
                    step.tool
                ));
            }
            // The client comes to the front only once the game's work is done: in gameplay the game pauses into its
            // menu behind it.
            let end = *phase == "teardown" || (*phase == "steps" && i + 1 == list.len());
            if step.tool == "focus" && (step.args["to"] != "client" || !end) {
                return Err(format!(
                    "{at}: focus in a plan is to: \"client\" only, as the last of steps or in teardown"
                ));
            }
            if let Some(t) = step.args.get("tag").and_then(Value::as_str) {
                if tags.contains(&t.to_string()) {
                    return Err(format!(
                        "{at}: tag {t:?} twice in the plan: its files would clash"
                    ));
                }
                tags.push(t.to_string());
            }
            steps.push(step);
        }
    }
    let n: usize = phases.iter().map(|(_, s)| s.len()).sum();
    if phases[0].1.is_empty() && phases[1].1.is_empty() || n > MAX_STEPS {
        return Err(format!(
            "plan: 1 to {MAX_STEPS} steps, at least one in setup or steps"
        ));
    }
    Ok(Plan {
        tag,
        phases,
        max_s,
        // serde_json's maps keep their keys sorted: the same plan always gives the same text.
        canonical: plan.to_string(),
    })
}

/// One step: `{"<tool>": {arguments}}`, `{"wait": seconds}` or `{"notice": text}`.
fn step(v: &Value, schemas: &Value, exec: bool) -> Result<Step, String> {
    let map = v.as_object().filter(|m| m.len() == 1);
    let (tool, args) = map.and_then(|m| m.iter().next()).ok_or(
        "a step is one {\"<tool>\": {arguments}}, {\"wait\": seconds} or {\"notice\": text}",
    )?;
    if tool == "notice" {
        let text = status::clean(args, "notice")?;
        if text.is_empty() {
            return Err("notice is text, not only spaces or control characters".into());
        }
        // One send, as any other verb.
        return Ok(Step {
            tool: tool.clone(),
            args: json!(text),
            est: VERB_S,
        });
    }
    if tool == "wait" {
        let s = args
            .as_f64()
            .filter(|s| *s > 0.0 && *s <= WAIT_MAX_S)
            .ok_or(format!("wait is seconds above 0, at most {WAIT_MAX_S}"))?;
        return Ok(Step {
            tool: tool.clone(),
            args: json!(s),
            est: s,
        });
    }
    if !TOOLS.contains(&tool.as_str()) {
        return Err(format!(
            "{tool:?} isn't a tool a plan calls: one of {}",
            TOOLS.join(", ")
        ));
    }
    let args = match args {
        Value::Null => json!({}),
        args => args.clone(),
    };
    let obj = args
        .as_object()
        .ok_or(format!("{tool}: its arguments are an object"))?;
    if let Some(key) = ["token", "wait"].into_iter().find(|k| obj.contains_key(*k)) {
        return Err(format!(
            "{tool}: no {key} in a step (the plan's call has it)"
        ));
    }
    let schema = schemas
        .as_array()
        .and_then(|t| t.iter().find(|t| t["name"] == *tool))
        .map(|t| &t["inputSchema"])
        .ok_or(format!("{tool}: no such tool"))?;
    valid(schema, &args, tool)?;
    Ok(Step {
        est: estimate(tool, &args, exec)?,
        tool: tool.clone(),
        args,
    })
}

/// `v` against `schema`, the portable subset quen's schemas use (mcp.rs: type, properties, required,
/// additionalProperties, items, minItems, maxItems, minimum, maximum, enum; `pattern` is left to the tool), no stricter
/// than the tools themselves. `token`, which the plan's call carries, isn't required.
fn valid(schema: &Value, v: &Value, at: &str) -> Result<(), String> {
    let ty = schema["type"].as_str();
    let ok = match ty {
        // The tools take a number or true / false as text where their schema says string (a cvar's set).
        Some("string") => v.is_string() || v.is_number() || v.is_boolean(),
        Some("integer") => v.is_i64() || v.is_u64(),
        Some("number") => v.is_number(),
        Some("boolean") => v.is_boolean(),
        Some("array") => v.is_array(),
        Some("object") => v.is_object(),
        _ => true,
    };
    if !ok {
        return Err(format!("{at}: not of type {}", ty.unwrap_or_default()));
    }
    if let Some(of) = schema["enum"].as_array()
        && !of.contains(v)
    {
        return Err(format!("{at}: one of {}", json!(of)));
    }
    if let Some(n) = v.as_f64() {
        let low = schema["minimum"].as_f64().filter(|m| n < *m);
        let high = schema["maximum"].as_f64().filter(|m| n > *m);
        if let Some(m) = low.or(high) {
            let side = if low.is_some() { "under" } else { "over" };
            return Err(format!("{at}: {n} is {side} {m}"));
        }
    }
    if let Some(items) = v.as_array() {
        let n = items.len() as u64;
        if schema["minItems"].as_u64().is_some_and(|m| n < m)
            || schema["maxItems"].as_u64().is_some_and(|m| n > m)
        {
            return Err(format!(
                "{at}: {n} items, not {} to {}",
                schema["minItems"].as_u64().unwrap_or(0),
                schema["maxItems"]
                    .as_u64()
                    .map_or("any".into(), |m| m.to_string())
            ));
        }
        for (i, item) in items.iter().enumerate() {
            valid(&schema["items"], item, &format!("{at}[{i}]"))?;
        }
    }
    if let Some(obj) = v.as_object() {
        let props = schema["properties"].as_object();
        for (key, item) in obj {
            match props.and_then(|p| p.get(key)) {
                Some(s) => valid(s, item, &format!("{at}.{key}"))?,
                None if schema["additionalProperties"] == false => {
                    return Err(format!("{at}: unknown argument {key:?}"));
                }
                None => {}
            }
        }
        let required = schema["required"].as_array().into_iter().flatten();
        if let Some(key) = required
            .filter_map(Value::as_str)
            .find(|k| *k != "token" && !obj.contains_key(*k))
        {
            return Err(format!("{at}: {key} is required"));
        }
    }
    Ok(())
}

/// About how long `tool` takes with `args`, in seconds ([`READ_S`] and the other constants; measure_ab's own estimate;
/// a window its secs plus 0.3 s, the design's §3.2; game_keys its holds, gaps and waits; a capture or window the status
/// line's hide wait too).
fn estimate(tool: &str, args: &Value, exec: bool) -> Result<f64, String> {
    let num = |key: &str, default: f64| args.get(key).and_then(Value::as_f64).unwrap_or(default);
    let hide = status::HIDE_WAIT.as_secs_f64();
    Ok(match tool {
        "game_console" => measure::CONSOLE_S,
        "game_keys" => {
            let tokens: Vec<&str> = args["tokens"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let plan = quen_core::input::plan(&tokens, HOLD_MS, GAP_MS, GRAVE)
                .map_err(|e| format!("game_keys: {e}"))?;
            let ms: u64 = plan
                .iter()
                .map(|e| match e {
                    Event::Sleep { ms, .. } => *ms,
                    Event::Key { .. } => 0,
                })
                .sum();
            ms as f64 / 1000.0
        }
        "game_weather" => VERB_S + num("settle_s", 0.0),
        "game_load" => LOAD_S,
        "game_screenshot" => SCREENSHOT_S + hide,
        "game_frame" => {
            let sides = args["sides"].as_array().map_or(1, Vec::len) as f64;
            let captured = if args.get("tag").is_some() { hide } else { 0.0 };
            VERB_S + sides * (SIDE_S + num("settle_ms", 250.0) / 1000.0) + captured
        }
        "measure_trace" => num("secs", 30.0) + 0.3 + hide,
        "measure_presentmon" => num("secs", 10.0) + 1.0 + hide,
        "measure_ab" => measure::ab_secs(args, exec).map_err(|e| format!("measure_ab: {e}"))?,
        "measure_image" => {
            let n = |key: &str| args[key].as_array().map_or(1, Vec::len) as f64;
            IMAGE_S * n("metrics") * n("captures") * n("crops")
        }
        "world_map" => crate::scene::map_calls(args) as f64 * MAP_VERB_S + MAP_S,
        t if t.starts_with("world_") || matches!(t, "game_scriptlog" | "game_listsaves") => READ_S,
        _ => VERB_S,
    })
}

pub(crate) fn call(session: &mut Session, call: &mut Call, args: &Value) -> Done {
    run(session, call, args).map_or_else(|done| done, Done::Ok)
}

/// A step's row of the result's table: where it ran, how it ended, its time against its estimate, and its own text and
/// number fields (a text cut at [`TEXT_MAX`]); its whole envelope goes to the result file.
fn row(phase: &str, n: usize, step: &Step, envelope: &Value, secs: f64) -> Value {
    let mut out = json!({"phase": phase, "n": n, "tool": step.tool, "ok": envelope["ok"],
                         "s": (secs * 100.0).round() / 100.0, "est_s": (step.est * 100.0).round() / 100.0});
    if envelope["ok"] != true {
        out["refused"] = envelope["refused"].clone();
        out["reason"] = envelope["reason"].clone();
    }
    if envelope["ledger"]
        .as_object()
        .is_some_and(|l| !l.is_empty())
    {
        out["ledger"] = envelope["ledger"].clone();
    }
    let envelope_keys = [
        "ok",
        "tool",
        "refused",
        "reason",
        "state",
        "timing_s",
        "artifacts",
        "ledger",
    ];
    for (key, v) in envelope.as_object().into_iter().flatten() {
        if envelope_keys.contains(&key.as_str()) {
            continue;
        }
        match v {
            Value::String(s) if s.chars().count() > TEXT_MAX => {
                let cut: String = s.chars().take(TEXT_MAX).collect();
                out[key] = json!(format!("{cut}... (whole in the result file)"));
            }
            Value::String(_) | Value::Number(_) | Value::Bool(_) => out[key] = v.clone(),
            _ => {}
        }
    }
    out
}

/// Writes `text` to `path` with a captures row (kind json, method run_plan): its id, if the ledger took it.
fn file(cx: &Ctx, call: &mut Call, path: &Path, text: &str) -> Result<Option<i64>, String> {
    fs::create_dir_all(measure::captures(cx))
        .and_then(|()| fs::write(path, text))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    call.artifact(path);
    let capture = Capture {
        boot_id: Some(cx.live.boot),
        path: measure::relative(cx, path),
        sha256: sha256_hex(text.as_bytes()),
        bytes: text.len() as i64,
        kind: "json".into(),
        method: Some("run_plan".into()),
        t: session::utc(SystemTime::now()),
        ..Capture::default()
    };
    let id = session::open_ledger(cx.config)
        .and_then(|mut l| l.add_capture(&capture).map_err(session::ledger_error))
        .ok();
    if let Some(id) = id {
        call.row("captures", id);
    }
    Ok(id)
}

/// Why the plan stops before its next step, if it must: a cancel, `max_s` passed, the game gone, quen's state off
/// gameplay and photo mode; else, before a step that needs the game in front, its menu closed (finding 88), what that
/// did.
fn before(
    cx: &Ctx,
    call: &Call,
    tool: &str,
    start: Instant,
    max_s: f64,
) -> Result<Option<Fields>, String> {
    if call.stopped() {
        return Err(format!("{} before it", call.stop_cause()));
    }
    if start.elapsed().as_secs_f64() > max_s {
        return Err(format!("max_s ({max_s} s) passed before it"));
    }
    if cx.live.job.pids().unwrap_or_default().is_empty() {
        return Err("the game exited".into());
    }
    // A long teleport fades (flags 257 after a 215 m game_place, the 0.1.12 live check): waited out.
    if let Err(last) = cx.wait_for(call, game::READY_MAX, game::in_game) {
        return Err(format!(
            "quen's state showed {} for {} s, neither gameplay nor photo mode",
            game::shown(last),
            game::READY_MAX.as_secs()
        ));
    }
    // The status line back after a step's capture, or sent again when due; not just before a capture, which takes it
    // down again, or a notice, which replaces it.
    if !status::captures(tool) && tool != "notice" {
        status::tick(cx);
    }
    if tool == "wait" || !status::needs_front(tool) {
        return Ok(None);
    }
    measure::game_back(cx, call).map_err(|done| crate::boot::reason(&done))
}

fn run(session: &mut Session, call: &mut Call, args: &Value) -> Result<Fields, Done> {
    let schemas = crate::mcp::tools();
    let token = json!({"token": args["token"]});
    let check = flag(args, "check")?;
    let brief = flag(args, "brief")?;
    let (plan, folder, run_refused) = {
        let cx = ctx(session, args, &["plan", "plan_file", "check", "brief"])?;
        // A check runs nothing, so it answers in a play session and with the user's controls too (boot 370's ask),
        // saying why a run would be refused; the session thread refuses a run with the user's controls first.
        let run_refused = match (cx.live.play, cx.hands) {
            (true, _) => Some(
                "run_plan runs in a test session: in a play session the game is the user's"
                    .to_string(),
            ),
            (false, Some(Hands::User)) => Some(crate::hands::user_has("run_plan")),
            _ => None,
        };
        if let Some(why) = run_refused.as_ref().filter(|_| !check) {
            return Err(why.clone().into());
        }
        let exec = doctor::has_exec(doctor::package_version(cx.config));
        (
            given(args, &schemas, exec)?,
            measure::captures(&cx),
            run_refused,
        )
    };
    let estimate = (plan.estimate() * 10.0).round() / 10.0;
    // A fade can't be foreseen: only a long move fades (7.5 s after a 215 m game_place, the 0.1.12 live check).
    let excludes = format!(
        "fade waits: up to {} s before a step (before_s in its row)",
        game::READY_MAX.as_secs()
    );
    let mut fields = Map::from_iter([
        ("tag".to_string(), json!(plan.tag)),
        ("estimate_s".into(), json!(estimate)),
        ("estimate_excludes".into(), json!(excludes)),
        ("max_s".into(), json!(plan.max_s)),
    ]);
    let listed: Vec<Value> = plan
        .phases
        .iter()
        .flat_map(|(phase, steps)| {
            steps.iter().enumerate().map(move |(i, s)| {
                json!({"phase": phase, "n": i + 1, "tool": s.tool, "est_s": (s.est * 100.0).round() / 100.0})
            })
        })
        .collect();
    let plan_path = folder.join(format!("{}-plan.json", plan.tag));
    let result_path = folder.join(format!("{}-result.json", plan.tag));
    if let Some(taken) = [&plan_path, &result_path].into_iter().find(|p| p.exists()) {
        return Err(format!("{} exists: pick a tag new in this session", taken.display()).into());
    }
    if estimate > plan.max_s {
        let why = format!(
            "the plan's estimate is {estimate} s, over max_s {} s: nothing run",
            plan.max_s
        );
        return Err(Done::RefusedWith(
            why,
            Map::from_iter([("steps".into(), json!(listed))]),
        ));
    }
    let sha = sha256_hex(plan.canonical.as_bytes());
    if check {
        fields.insert("steps".into(), json!(listed));
        fields.insert("sha256".into(), json!(sha));
        fields.extend(run_refused.map(|why| ("run_refused".to_string(), json!(why))));
        return Ok(fields);
    }
    if estimate > JOB_S && !call.detached() {
        let why = format!(
            "the plan's estimate is {estimate} s: a plan over {JOB_S} s runs as a job (wait: false, then job_status). \
             Nothing run"
        );
        return Err(why.into());
    }
    let (start, wall) = (Instant::now(), SystemTime::now());
    let started = session::utc_ms(wall);
    // A step's start: seconds from the run's (started, UTC).
    let start_s = |t: Instant| json!(((t - start).as_secs_f64() * 100.0).round() / 100.0);
    // A row's start, also as its time (UTC, finding 158); a step's own `at` (game_asi's: its export's call, after its
    // checks) as `called_at`.
    let stamp = |row: &mut Value, t: Instant| {
        if let Some(own) = row.as_object_mut().and_then(|r| r.remove("at")) {
            row["called_at"] = own;
        }
        row["start_s"] = start_s(t);
        row["at"] = json!(session::utc_ms(wall + (t - start)));
    };
    let mut aborted = None;
    let freecam_before = {
        let cx = ctx(session, &token, &[])?;
        // The checks before every step that need no change, before the plan's file is written.
        before(&cx, call, "wait", start, plan.max_s)
            .map_err(|why| format!("{why}: nothing run"))?;
        call.lap("check");
        let plan_id = file(&cx, call, &plan_path, &plan.canonical).map_err(Done::Refused)?;
        fields.insert(
            "plan".into(),
            json!({"path": plan_path, "sha256": sha, "capture_id": plan_id}),
        );
        eprintln!(
            "{} quen: run_plan {} ({sha}) started, estimate {estimate} s",
            session::utc_ms(SystemTime::now()),
            plan.tag
        );
        if let Some(shown) = status::measuring(&cx, call, estimate.ceil() as u64, None, &mut None) {
            fields.insert("status".into(), json!(shown));
        }
        cx.live.in_plan.set(true);
        cx.live.freecam.get()
    };
    let (mut table, mut envelopes, mut ran) = (Vec::new(), Vec::new(), false);
    'run: for (phase, steps) in plan.phases[..2].iter() {
        for (i, step) in steps.iter().enumerate() {
            let at = format!("{phase} step {} ({})", i + 1, step.tool);
            let ready = Instant::now();
            let checked = ctx(session, &token, &[])
                .and_then(|cx| before(&cx, call, &step.tool, start, plan.max_s));
            let waited = ready.elapsed().as_secs_f64();
            let back = match checked {
                Ok(back) => back,
                Err(why) => {
                    aborted = Some(format!("{at}: {why}"));
                    break 'run;
                }
            };
            ran = true;
            call.progress(&format!("run_plan {at}"));
            let t = Instant::now();
            let mut envelope = match step.tool.as_str() {
                "wait" => {
                    let waited = measure::settle(call, Duration::from_secs_f64(step.est), &at);
                    let why = (!waited).then(|| format!("{} during it", call.stop_cause()));
                    json!({"ok": waited, "tool": "wait", "refused": false, "reason": why})
                }
                // quen's line says it until the next notice step or the plan's end; its status as any call's.
                "notice" => {
                    let text = step.args.as_str().unwrap_or_default();
                    let line = status::State::Notice(status::Label::new(text));
                    let shown = ctx(session, &token, &[])
                        .ok()
                        .and_then(|cx| status::set(&cx, None, line));
                    json!({"ok": true, "tool": "notice", "refused": false, "reason": null, "status": shown})
                }
                tool => {
                    let mut step_args = step.args.clone();
                    step_args["token"] = token["token"].clone();
                    let (done, each) =
                        session.nested(call, tool, &step_args, *phase == "setup", true);
                    let envelope = session.envelope(tool, each, done);
                    call.merge(&envelope);
                    envelope
                }
            };
            if let Some(back) = back {
                envelope["game_back"] = json!(back);
            }
            let mut row = row(phase, i + 1, step, &envelope, t.elapsed().as_secs_f64());
            stamp(&mut row, t);
            // The checks before it: a fade waited out, the game brought back (not in its s).
            if waited >= 0.1 {
                row["before_s"] = json!((waited * 100.0).round() / 100.0);
            }
            envelope["phase"] = json!(phase);
            envelope["n"] = json!(i + 1);
            envelope["start_s"] = start_s(t);
            envelopes.push(envelope);
            let failed =
                (row["ok"] != true).then(|| row["reason"].as_str().unwrap_or_default().to_string());
            table.push(row);
            if let Some(why) = failed {
                aborted = Some(format!("{at}: {why}"));
                break 'run;
            }
        }
    }
    let took = (start.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    call.lap("steps");
    // The teardown, on every way out once a step ran: each step whatever the one before did, a cancel of the plan
    // stopping none (a shutdown or the connection closing still do).
    let mut torn = Vec::new();
    for (i, step) in plan.phases[2].1.iter().enumerate().filter(|_| ran) {
        if session.live.is_none() {
            torn.push(
                json!({"phase": "teardown", "n": i + 1, "tool": step.tool, "ok": false,
                             "reason": "the session ended"}),
            );
            continue;
        }
        // A fade is waited out here too (the 0.1.12 live check: the teardown was refused under one), on a call of its
        // own so a cancel of the plan doesn't end the wait; then the step runs whatever quen's state shows.
        let t = Instant::now();
        if let Ok(cx) = ctx(session, &token, &[]) {
            let own = session.call(call.conn.clone(), Value::Null, None);
            let _ = cx.wait_for(&own, game::READY_MAX, game::in_game);
        }
        let begun = Instant::now();
        let mut step_args = step.args.clone();
        step_args["token"] = token["token"].clone();
        let (done, each) = session.nested(call, &step.tool, &step_args, false, false);
        let mut envelope = session.envelope(&step.tool, each, done);
        call.merge(&envelope);
        let mut torn_row = row(
            "teardown",
            i + 1,
            step,
            &envelope,
            t.elapsed().as_secs_f64(),
        );
        stamp(&mut torn_row, begun);
        torn.push(torn_row);
        envelope["phase"] = json!("teardown");
        envelope["n"] = json!(i + 1);
        envelope["start_s"] = start_s(begun);
        envelopes.push(envelope);
    }
    if ran {
        call.lap("teardown");
    }
    // A free camera the plan turned on (as quen last read it) goes off after the teardown, and the result says so.
    let mut freecam_left = None;
    if !freecam_before
        && let Ok(cx) = ctx(session, &token, &[])
        && let Some(off) = crate::freecam::off_if_on(&cx)
    {
        let said = off.unwrap_or_else(|why| {
            let why = format!("the plan left the free camera on; turning it off failed: {why}");
            freecam_left = Some(why.clone());
            why
        });
        fields.insert("freecam".into(), json!(said));
    }
    if let Some(live) = &session.live {
        live.in_plan.set(false);
    }
    fields.insert("started".into(), json!(started));
    fields.insert("took_s".into(), json!(took));
    // brief (finding 167): only the rows of steps that weren't ok; every step's whole result is in the result file.
    let shown = |r: &&Value| !brief || r["ok"] != true;
    table.retain(|r| shown(&r));
    fields.insert("steps".into(), json!(table));
    let torn_shown: Vec<&Value> = torn.iter().filter(shown).collect();
    if !torn_shown.is_empty() {
        fields.insert("teardown".into(), json!(torn_shown));
    }
    if let Some(why) = &aborted {
        fields.insert("aborted".into(), json!(why));
    }
    let result = json!({"tag": plan.tag, "plan_sha256": sha, "estimate_s": estimate, "started": started,
                        "took_s": took, "aborted": aborted, "steps": envelopes});
    let text = serde_json::to_string_pretty(&result).unwrap_or_default();
    let written = ctx(session, &token, &[]).and_then(|cx| file(&cx, call, &result_path, &text));
    match written {
        Ok(id) => fields.insert(
            "result".into(),
            json!({"path": result_path, "capture_id": id}),
        ),
        Err(why) => fields.insert("result_error".into(), json!(why)),
    };
    eprintln!(
        "{} quen: run_plan {} ({sha}) ended after {took} s: {}",
        session::utc_ms(SystemTime::now()),
        plan.tag,
        aborted.as_deref().unwrap_or("every step ok")
    );
    let torn_failed = torn.iter().filter(|r| r["ok"] != true).map(|r| {
        let tool = r["tool"].as_str().unwrap_or_default();
        format!(
            "teardown step {} ({tool}): {}",
            r["n"],
            r["reason"].as_str().unwrap_or_default()
        )
    });
    let failed: Vec<String> = aborted
        .into_iter()
        .chain(torn_failed)
        .chain(freecam_left)
        .collect();
    match failed.is_empty() {
        true => Ok(fields),
        false => Err(Done::Failed(failed.join("; "), fields)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::tests::{fake_game_until, reply, served, token};
    use crate::game::tests::Fake;
    use quen_core::protocol::{Request, Verb};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    /// A stand-in game for plans until the flag is set, the player at the origin: world.get reads the last settime
    /// back, exec calls any function but `nope`, scene.frame / scene.ray / cam.* serve game_frame, and world.actors
    /// one walker standing by.
    fn game(fx: &Fake) -> (std::thread::JoinHandle<Vec<Request>>, Arc<AtomicBool>) {
        let stop = Arc::new(AtomicBool::new(false));
        let time = Mutex::new(json!({"day": 1, "hour": 0}));
        let answer = Box::new(move |r: &Request| {
            let body = json!({"id": -7, "name": "Geralt", "entity": "geralt", "player": true, "pos": [0, 0, 0],
                "heading": 0, "head": [0, 0, 1.7], "torso": [0, 0, 1.2], "in_front": true, "x": 0, "y": 0,
                "share": 0.14, "box_whole": true, "distance": 3, "visible_points": 3,
                "visible": {"head": true, "torso": true, "origin": true}});
            let (ok, data) = match &r.verb {
                Verb::SetTime { day, hour } => {
                    *time.lock().unwrap() = json!({"day": day, "hour": hour});
                    (true, None)
                }
                Verb::WorldGet {} => (
                    true,
                    Some(
                        json!({"player": {"pos": [0, 0, 0], "heading": 0}, "weather": "WT_Clear",
                        "time": *time.lock().unwrap()}),
                    ),
                ),
                Verb::Exec { function, .. } => (
                    function != "nope",
                    Some(json!({"line": format!("{function}()"), "log": ""})),
                ),
                Verb::SceneFrame { .. } => (true, Some(json!({"found": 1, "entities": [body]}))),
                Verb::SceneRay { segments, .. } => {
                    let clear =
                        json!({"hit": false, "pos": null, "normal": null, "distance": null});
                    (true, Some(json!(vec![clear; segments.len() / 6])))
                }
                Verb::CamSet { pos, rot, fov } => (
                    true,
                    Some(json!({"camera": "photomode", "pos": pos, "rot": rot, "fov": fov})),
                ),
                Verb::CamNoclip { .. } | Verb::Notice { .. } | Verb::NoticeHide {} => (true, None),
                Verb::WorldActors { .. } => (
                    true,
                    Some(
                        json!({"found": 1, "actors": [{"id": 9, "pos": [1, 0.5, 0], "heading": 0,
                        "velocity": [0, 0, 0], "entity": "walker", "actor": true}]}),
                    ),
                ),
                v => panic!("{v:?}"),
            };
            vec![reply(r.id, ok, "ok", data)]
        });
        (fake_game_until(&token(fx), answer, stop.clone()), stop)
    }

    /// A served Fake whose state shows photo mode (valid and photo).
    fn photo(test: &str) -> Fake {
        let fx = served(test);
        let log = fx.dir.join("game/bin/x64_dx12/W3QuenState.log");
        fs::write(log, "push flags=129\n").unwrap();
        fx
    }

    fn run(session: &mut Session, args: Value) -> Value {
        let mut call = session.call(crate::mcp::Conn::nobody(), Value::Null, None);
        let done = super::call(session, &mut call, &args);
        session.envelope("run_plan", call, done)
    }

    /// run_plan's arguments for `plan`, as JSON text (a string: that text).
    fn args(plan: Value) -> Value {
        let text = match plan {
            Value::String(text) => text,
            plan => plan.to_string(),
        };
        json!({"token": "tok", "plan": text})
    }

    /// The design's accept: setup, a framed set (game_frame), a trace and an image metric as one call. The setup is
    /// noted for `again`, the steps and the teardown aren't; the plan and the result are files with captures rows, and
    /// the envelope lists every step's rows. The estimate stays within 20 % of the run for a plan of a wait, a trace
    /// window and verbs (here game_frame's sides take no screenshot, which its estimate counts).
    #[test]
    fn a_plan_runs_setup_a_framing_and_a_trace_as_one_call() {
        let fx = photo("plan-run");
        let (server, stop) = game(&fx);
        let mut session = fx.session();
        session.noted().clear();
        let shot = crate::image::tests::srgb8(1, 1, &[[255, 255, 255]]);
        let shot = crate::image::tests::stored(
            &fx,
            "A1.png",
            &shot,
            "printwindow",
            Some(quen_core::hdr::Encoding::Srgb8),
        );
        let plan = json!({
            "tag": "p1",
            "setup": [{"game_settime": {"day": 3, "hour": 12}}, {"game_exec": {"line": "preset(2)"}}],
            "steps": [
                {"game_frame": {"sides": ["front", "left"], "distance": 3}},
                {"measure_trace": {"tag": "walk", "secs": 1}},
                {"world_get": {}},
                {"measure_image": {"capture": "s1/A1.png", "metrics": ["luminance"]}},
            ],
            "teardown": [{"game_exec": {"line": "preset(0)"}}],
        });
        let out = run(&mut session, args(plan.clone()));
        assert_eq!(out["ok"], true, "{out}");
        let rows = out["steps"].as_array().unwrap();
        assert_eq!(rows.len(), 6, "{out}");
        assert!(rows.iter().all(|r| r["ok"] == true), "{out}");
        assert_eq!(rows[3]["tool"], "measure_trace");
        assert!(rows[3]["ledger"]["measurements"].is_array(), "{out}");
        assert_eq!(
            rows[5]["ledger"]["measurements"].as_array().unwrap().len(),
            4,
            "{out}"
        );
        assert_eq!(rows[5]["est_s"], 1.5, "{out}");
        assert!(
            out["estimate_excludes"]
                .as_str()
                .unwrap()
                .starts_with("fade waits"),
            "{out}"
        );
        assert_eq!(out["teardown"][0]["ok"], true, "{out}");
        // Only the setup is noted for again, in order, without the token.
        let noted: Vec<Value> = session.noted().clone();
        assert_eq!(
            noted,
            [
                json!({"tool": "game_settime", "args": {"day": 3, "hour": 12}}),
                json!({"tool": "game_exec", "args": {"line": "preset(2)"}}),
            ]
        );
        assert!(!session.live.as_ref().unwrap().in_plan.get());
        // The plan's canonical JSON and the result, each with a captures row, beside the trace's CSV.
        let dir = fx.dir.join("data/captures/s1");
        let saved = fs::read_to_string(dir.join("p1-plan.json")).unwrap();
        assert_eq!(saved, plan.to_string());
        assert_eq!(out["plan"]["sha256"], sha256_hex(saved.as_bytes()));
        let result = fs::read_to_string(dir.join("p1-result.json")).unwrap();
        let result: Value = serde_json::from_str(&result).unwrap();
        let steps = result["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 7, "every envelope, the teardown's too");
        assert_eq!(steps[2]["sides"][1]["side"], "left");
        // When each step started: seconds from the run's start (UTC), in order, in the rows and the file alike.
        assert_eq!(result["started"], out["started"]);
        assert!(
            result["started"].as_str().unwrap().ends_with('Z'),
            "{result}"
        );
        let starts: Vec<f64> = steps
            .iter()
            .map(|s| s["start_s"].as_f64().unwrap())
            .collect();
        assert!(starts.is_sorted(), "{starts:?}");
        assert_eq!(out["steps"][1]["start_s"], steps[1]["start_s"], "{out}");
        // Every row's start as a time too (finding 158): UTC as started, in order, the teardown's included.
        let ats: Vec<&str> = rows
            .iter()
            .chain(out["teardown"].as_array().unwrap())
            .map(|r| r["at"].as_str().unwrap())
            .collect();
        assert!(
            ats.iter().all(|a| a.ends_with('Z') && a.len() == 24),
            "{ats:?}"
        );
        assert!(ats.is_sorted() && ats[0] >= out["started"].as_str().unwrap());
        let db =
            quen_core::ledger::Ledger::open_readonly(fx.dir.join("data/state/quen.db")).unwrap();
        let sql = "SELECT path, method, id FROM captures WHERE id > ?1 ORDER BY id";
        let captures = db
            .query(sql, &[json!(shot)], Duration::from_secs(5))
            .unwrap()
            .rows;
        let named: Vec<&[Value]> = captures.iter().map(|r| &r[..2]).collect();
        assert_eq!(
            named,
            [
                [json!("s1/p1-plan.json"), json!("run_plan")],
                [json!("s1/walk-trace.csv"), json!("actor_trace")],
                [json!("s1/p1-result.json"), json!("run_plan")],
            ]
        );
        // The envelope lists them all, the trace step's CSV too.
        let ids: Vec<Value> = captures.iter().map(|r| r[2].clone()).collect();
        assert_eq!(out["ledger"]["captures"], json!(ids), "{out}");
        let sql = "SELECT DISTINCT capture_id, method_family FROM measurements WHERE metric LIKE 'luminance%'";
        let image = db.query(sql, &[], Duration::from_secs(5)).unwrap().rows;
        assert_eq!(image, [[json!(shot), json!("screenshot")]]);
        // A tag taken refuses the next plan before anything.
        let again = run(&mut session, args(plan));
        assert_eq!(again["refused"], true, "{again}");
        // The estimate against the run: a wait, a window and verbs, with the agent's controls (the status line up, so
        // the window waits for its hide).
        fx.shared.set_hands(Some(crate::hands::Hands::Agent));
        let timed = json!({"tag": "p2", "setup": [{"game_settime": {"day": 4, "hour": 9}}],
            "steps": [{"measure_trace": {"tag": "t2", "secs": 3}}, {"wait": 2}, {"game_exec": {"line": "x()"}},
                      {"world_get": {}}]});
        let out = run(&mut session, args(timed));
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
        assert_eq!(out["ok"], true, "{out}");
        let (est, took) = (
            out["estimate_s"].as_f64().unwrap(),
            out["took_s"].as_f64().unwrap(),
        );
        assert!(
            (est - took).abs() <= 0.2 * took,
            "estimate {est} s, ran {took} s"
        );
    }

    /// The 0.1.12 live check (lc1b): a long move fades the game (flags 257), and the next step and the teardown were
    /// refused. Each waits for gameplay or photo mode first: here each exec line fades the game for 1 s.
    #[test]
    fn a_fade_is_waited_out_before_a_step_and_the_teardown() {
        let fx = photo("plan-fade");
        let log = fx.dir.join("game/bin/x64_dx12/W3QuenState.log");
        let stop = Arc::new(AtomicBool::new(false));
        let answer = Box::new(move |r: &Request| {
            let Verb::Exec { function, .. } = &r.verb else {
                panic!("{:?}", r.verb)
            };
            fs::write(&log, "push flags=257\n").unwrap();
            let log = log.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(1));
                fs::write(log, "push flags=1\n").unwrap();
            });
            let data = json!({"line": format!("{function}()"), "log": ""});
            vec![reply(r.id, function != "nope", "ok", Some(data))]
        });
        let server = fake_game_until(&token(&fx), answer, stop.clone());
        let mut session = fx.session();
        let plan = json!({"tag": "fade", "setup": [{"game_exec": {"line": "on()"}}],
            "steps": [{"game_exec": {"line": "nope()"}}],
            "teardown": [{"game_exec": {"line": "off()"}}]});
        let t = Instant::now();
        let out = run(&mut session, args(plan));
        stop.store(true, Ordering::Relaxed);
        let sent: Vec<String> = server
            .join()
            .unwrap()
            .into_iter()
            .filter_map(|r| match r.verb {
                Verb::Exec { function, .. } => Some(function),
                _ => None,
            })
            .collect();
        assert_eq!(sent, ["on", "nope", "off"], "{out}");
        assert!(
            out["aborted"]
                .as_str()
                .unwrap()
                .starts_with("steps step 1 (game_exec): "),
            "{out}"
        );
        assert_eq!(out["teardown"][0]["ok"], true, "{out}");
        assert!(t.elapsed() >= Duration::from_secs(2), "{:?}", t.elapsed());
        // The wait before the step, outside its own s.
        let before = out["steps"][1]["before_s"].as_f64().unwrap_or_default();
        assert!(before >= 0.5, "{out}");
    }

    /// A step that doesn't succeed ends the run there; the teardown still runs, every step of it; the steps after it
    /// never do.
    #[test]
    fn an_abort_runs_the_teardown_and_no_later_step() {
        let fx = photo("plan-abort");
        let (server, stop) = game(&fx);
        let mut session = fx.session();
        let plan = json!({"tag": "ab", "setup": [{"game_exec": {"line": "on()"}}],
            "steps": [{"game_exec": {"line": "nope()"}}, {"game_exec": {"line": "never()"}}],
            "teardown": [{"game_exec": {"line": "nope()"}}, {"game_exec": {"line": "off()"}}]});
        let out = run(&mut session, args(plan));
        stop.store(true, Ordering::Relaxed);
        let sent: Vec<String> = server
            .join()
            .unwrap()
            .into_iter()
            .filter_map(|r| match r.verb {
                Verb::Exec { function, .. } => Some(function),
                _ => None,
            })
            .collect();
        assert_eq!(sent, ["on", "nope", "nope", "off"]);
        let reason = out["reason"].as_str().unwrap_or_default();
        assert!(
            out["ok"] == false
                && out["refused"] == false
                && reason.starts_with("steps step 1 (game_exec): ")
                && reason.contains("; teardown step 1 (game_exec): "),
            "{out}"
        );
        let aborted = reason.split("; teardown").next().unwrap();
        assert_eq!(out["aborted"], aborted, "{out}");
        assert_eq!(out["teardown"][1]["ok"], true, "{out}");
        assert!(fx.dir.join("data/captures/s1/ab-result.json").is_file());
    }

    /// Finding 167: brief leaves the rows of steps that worked out of the answer, not out of the result file; a failed
    /// row stays whole, and the rest of the answer is as without it.
    #[test]
    fn brief_answers_only_the_rows_not_ok() {
        let fx = photo("plan-brief");
        let (server, stop) = game(&fx);
        let mut session = fx.session();
        // 29 steps that work, then one that fails, as in a 30-step plan.
        let plan = |tag: &str, brief: bool| {
            let mut steps: Vec<Value> = (0..29)
                .map(|i| match i % 2 {
                    0 => json!({"game_settime": {"day": 1, "hour": i % 24}}),
                    _ => json!({"game_exec": {"line": format!("step{i}()")}}),
                })
                .collect();
            steps.push(json!({"game_exec": {"line": "nope()"}}));
            let plan =
                json!({"tag": tag, "steps": steps, "teardown": [{"game_exec": {"line": "off()"}}]});
            let mut args = args(plan);
            args["brief"] = json!(brief);
            args
        };
        let full = run(&mut session, plan("full", false));
        let brief = run(&mut session, plan("brief", true));
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
        let (full_n, brief_n) = (full.to_string().len(), brief.to_string().len());
        eprintln!("run_plan 30 steps, the last failed: full {full_n} bytes, brief {brief_n} bytes");
        assert_eq!(full["steps"].as_array().unwrap().len(), 30, "{full}");
        assert_eq!(full["teardown"][0]["ok"], true, "{full}");
        let rows = brief["steps"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{brief}");
        for key in [
            "phase", "n", "tool", "ok", "refused", "reason", "est_s", "at",
        ] {
            assert!(!rows[0][key].is_null(), "{key}: {brief}");
            if key != "at" {
                assert_eq!(rows[0][key], full["steps"][29][key], "{key}: {brief}");
            }
        }
        assert!(brief.get("teardown").is_none(), "{brief}");
        let aborted = brief["aborted"].as_str().unwrap();
        assert!(
            aborted.starts_with("steps step 30 (game_exec): "),
            "{brief}"
        );
        for key in ["started", "took_s", "estimate_s", "timing_s", "artifacts"] {
            assert!(!brief[key].is_null(), "{key}: {brief}");
        }
        let path = brief["result"]["path"].as_str().unwrap();
        assert!(path.ends_with("brief-result.json"), "{brief}");
        let result = fs::read_to_string(fx.dir.join("data/captures/s1/brief-result.json")).unwrap();
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(
            result["steps"].as_array().unwrap().len(),
            31,
            "every step's, the teardown's too"
        );
        assert!(brief_n * 3 < full_n, "{full_n} {brief_n}");
    }

    /// A notice step's text (control characters stripped) is quen's line from that step to the next notice step; after
    /// the plan the session thread puts the usual line back. focus to client, as the last of the steps, runs as the
    /// tool (this test's connection has no client window, so it refuses), and check lists it.
    #[test]
    fn a_notice_labels_the_line_and_focus_to_client_ends_the_steps() {
        let fx = photo("plan-notice");
        let (server, stop) = game(&fx);
        let mut session = fx.session();
        let plan = json!({"tag": "n", "steps": [{"notice": "A: the game's\u{7} hair"}, {"world_get": {}},
            {"notice": "B"}, {"focus": {"to": "client"}}]});
        let mut check = args(plan.clone());
        check["check"] = json!(true);
        let listed = run(&mut session, check);
        assert_eq!(listed["steps"][3]["tool"], "focus", "{listed}");
        let out = run(&mut session, args(plan));
        let aborted = out["aborted"].as_str().unwrap_or_default();
        assert!(
            aborted.starts_with("steps step 4 (focus): no client"),
            "{out}"
        );
        // quen's own line, not the game's word (finding 156: modQuen answers "notice shown" to every line).
        assert_eq!(out["steps"][0]["status"], "notice line shown", "{out}");
        status::poll(&session);
        stop.store(true, Ordering::Relaxed);
        let notices: Vec<String> = server
            .join()
            .unwrap()
            .into_iter()
            .filter_map(|r| match r.verb {
                Verb::Notice { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            [
                "quen: A: the game's hair",
                "quen: B",
                "quen: agent at work. Please keep off the mouse and keys."
            ]
        );
    }

    /// Refused before any step runs, nothing written: a bad plan, a step its tool's schema refuses or no plan may make,
    /// a clash, an estimate over max_s, one over 300 s outside a job. check runs nothing either.
    #[test]
    fn a_plan_is_checked_before_any_step_runs() {
        let fx = photo("plan-refuse");
        let mut session = fx.session();
        let step = |s: Value| json!({"tag": "x", "steps": [s]});
        for (plan, why) in [
            (json!("{"), "plan: "),
            (
                json!({"tag": "x", "steps": [], "after": []}),
                "unknown key \"after\"",
            ),
            (
                json!({"tag": "a b", "steps": [{"world_get": {}}]}),
                "tag is",
            ),
            (
                json!({"tag": "x", "steps": []}),
                "at least one in setup or steps",
            ),
            (
                step(json!({"session_launch": {}})),
                "isn't a tool a plan calls",
            ),
            (step(json!({"game_save": {}})), "isn't a tool a plan calls"),
            (step(json!({"mem_patch": {}})), "isn't a tool a plan calls"),
            (step(json!({"world_get": {}, "wait": 1})), "a step is one"),
            (
                step(json!({"game_settime": {"day": 1}})),
                "hour is required",
            ),
            (
                step(json!({"game_exec": {"line": "x()", "tok": 1}})),
                "unknown argument \"tok\"",
            ),
            (
                step(json!({"game_settime": {"day": "x", "hour": 1}})),
                "game_settime.day: not of type integer",
            ),
            (
                step(json!({"game_frame": {"sides": []}})),
                "game_frame.sides: 0 items",
            ),
            (
                step(json!({"game_frame": {"distance": 0.1}})),
                "0.1 is under 0.5",
            ),
            (
                step(json!({"game_photo": {"action": "fly"}})),
                "game_photo.action: one of",
            ),
            (
                step(json!({"world_get": {"token": "tok"}})),
                "no token in a step",
            ),
            (
                step(json!({"game_keys": {"tokens": ["nokey"]}})),
                "game_keys: ",
            ),
            (
                step(json!({"measure_ab": {"tag": "ab", "states": [
                    {"label": "A", "actions": []}, {"label": "A", "actions": []}]}})),
                "measure_ab: both states are labelled",
            ),
            (step(json!({"wait": 0})), "wait is seconds"),
            (
                json!({"tag": "x", "steps": [{"world_get": {}}], "teardown": [{"wait": 1}]}),
                "no wait in teardown",
            ),
            (step(json!({"notice": 7})), "notice must be a string"),
            (
                step(json!({"notice": "x".repeat(status::NOTE_MAX + 1)})),
                "over 64",
            ),
            (step(json!({"notice": "\u{7} "})), "notice is text"),
            (
                json!({"tag": "x", "steps": [{"world_get": {}}], "teardown": [{"notice": "x"}]}),
                "no notice in teardown",
            ),
            (
                step(json!({"focus": {"to": "game"}})),
                "focus in a plan is to: \"client\" only",
            ),
            (
                json!({"tag": "x", "steps": [{"focus": {"to": "client"}}, {"world_get": {}}]}),
                "focus in a plan",
            ),
            (
                json!({"tag": "x", "setup": [{"focus": {"to": "client"}}], "steps": [{"world_get": {}}]}),
                "focus in a plan",
            ),
            (
                json!({"tag": "x", "steps": [{"measure_trace": {"tag": "t"}}, {"game_screenshot": {"tag": "t"}}]}),
                "tag \"t\" twice",
            ),
            (
                json!({"tag": "x", "steps": [{"wait": 100}], "max_s": 50}),
                "over max_s 50 s",
            ),
            (
                json!({"tag": "x", "steps": [{"wait": 400}]}),
                "runs as a job",
            ),
        ] {
            let out = run(&mut session, args(plan.clone()));
            let reason = out["reason"].as_str().unwrap_or_default();
            assert!(
                out["refused"] == true && reason.contains(why),
                "{plan}: {out}"
            );
        }
        // Finding 169: a plan_file, refused the same way, its path named and its text never quoted.
        let path = |name: &str| fx.dir.join(name).display().to_string();
        let put = |name: &str, bytes: &[u8]| {
            fs::write(fx.dir.join(name), bytes).unwrap();
            path(name)
        };
        let good = put(
            "good.json",
            br#"{"tag": "f", "steps": [{"world_get": {}}]}"#,
        );
        let relative = "good.json".to_string();
        let share = r"\\127.0.0.1\none\good.json".to_string();
        let device = format!(r"\\?\{good}");
        let mut big = b"secret".to_vec();
        big.resize(FILE_MAX as usize + 1, b' ');
        for (file, why) in [
            (relative, "not an absolute path on a local drive"),
            (share.replace('\\', "/"), "not an absolute path on a local"),
            (share, "not an absolute path on a local drive"),
            (device, "not an absolute path on a local drive"),
            (r"C:good.json".into(), "not an absolute path on a local"),
            (path("missing.json"), "os error 2"),
            (fx.dir.display().to_string(), "not a file"),
            (put("big.json", &big), "over 1048576 bytes"),
            (put("utf16.json", b"\xff\xfes\0e\0c\0"), "not UTF-8"),
            (
                put("bad.json", br#"{"secret": secret}"#),
                "line 1 column 12",
            ),
            (put("other.json", br#"{"secret": "secret"}"#), "tag is"),
        ] {
            let out = run(&mut session, json!({"token": "tok", "plan_file": file}));
            let reason = out["reason"].as_str().unwrap_or_default();
            assert!(
                out["refused"] == true && reason.contains(why) && reason.contains(&file),
                "{file}: {out}"
            );
            assert!(!out.to_string().contains("secret"), "{file}: {out}");
        }
        for args in [
            json!({"token": "tok"}),
            json!({"token": "tok", "plan": "{}", "plan_file": good}),
            json!({"token": "tok", "plan_file": 7}),
        ] {
            let out = run(&mut session, args.clone());
            let reason = out["reason"].as_str().unwrap_or_default();
            assert!(
                out["refused"] == true && reason.contains("plan_file"),
                "{args}: {out}"
            );
        }
        // check: the steps and the estimate, nothing run or written.
        let plan = json!({"tag": "c", "setup": [{"game_settime": {"day": 1, "hour": 2}}],
            "steps": [{"measure_ab": {"tag": "ab", "settle": 2, "secs": 3, "states": [
                {"label": "A", "actions": [{"cvar": "X/Y", "set": 1}]},
                {"label": "B", "actions": [{"cvar": "X/Y", "set": 2}]}]}}, {"wait": 1}]});
        let text = format!("\u{feff}{plan:#}");
        let mut check = args(plan);
        check["check"] = json!(true);
        let out = run(&mut session, check.clone());
        assert_eq!(out["ok"], true, "{out}");
        // The same plan as a file, laid out otherwise and with a BOM: the same answer, its sha256 too.
        let file =
            json!({"token": "tok", "check": true, "plan_file": put("c.json", text.as_bytes())});
        let from_file = run(&mut session, file);
        assert!(out["sha256"].is_string(), "{out}");
        for key in ["ok", "sha256", "steps", "estimate_s"] {
            assert_eq!(from_file[key], out[key], "{key}: {from_file}");
        }
        assert!(out.get("run_refused").is_none(), "{out}");
        // settime 0.2, 4 windows of 2 + 3 + 0.5 + the status line's 0.5 s hide, each after the line naming its state
        // (0.5 s for the game's answer, and the 1 s its 3 s needs past the settle), the wait 1; and the plan's
        // measuring line, confirmed after 0.5 s, up 5 s before its first window: 0.5 + 4.8 s more after the settime.
        assert_eq!(out["estimate_s"], 36.5, "{out}");
        assert_eq!(out["steps"][1]["est_s"], 30.0, "{out}");
        // Boot 370's ask: a check also with the user's controls and in a play session, run_refused saying why a run
        // is refused; the run itself stays refused.
        for (hands, play, why) in [
            (Hands::User, false, "the user has the controls"),
            (Hands::Agent, true, "in a play session"),
        ] {
            fx.shared.set_hands(Some(hands));
            session.live.as_mut().unwrap().play = play;
            check["check"] = json!(true);
            let out = run(&mut session, check.clone());
            let refused = out["run_refused"].as_str().unwrap_or_default();
            assert!(out["ok"] == true && refused.contains(why), "{out}");
            check["check"] = json!(false);
            let out = run(&mut session, check.clone());
            let reason = out["reason"].as_str().unwrap_or_default();
            assert!(out["refused"] == true && reason.contains(why), "{out}");
        }
        assert!(!fx.dir.join("data/captures/s1").exists(), "nothing written");
    }
}
