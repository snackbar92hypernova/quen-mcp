//! quen's client for its in-game command channel, and the tools that need nothing else:
//! `game_listsaves`, `game_pause`, `game_settime`, `game_weather` and `game_teleport`. game_load and the launch's named
//! save use it too (game.rs, boot.rs). W3Quen.asi serves `\\.\pipe\quen-w3-<token>` only when quen launched the game
//! with that token and quen's pid (session.rs), and only to that pid; quen in turn talks only to the session's game.
//! JSON lines, quen-core's `protocol`. One verb per connection: when quen leaves, the ASI drops what still waits, so a
//! verb quen gave up on never runs late.

use std::io::{ErrorKind, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use quen_core::bridge_log::{PHOTO, VALID};
use quen_core::protocol::{
    self, MAX_ACTORS, MAX_ACTORS_RADIUS, MAX_ITEM_COUNT, MAX_REPLY_BYTES, Reply, Request, Verb,
};
use serde_json::{Map, Value, json};

use crate::doctor;
use crate::game::{self, Ctx, Fields, ctx, schema, text};
use crate::session::{Call, Done, Session};
use crate::win::Pipe;

/// How long a reply may take, and each request's ttl_ms (the ASI drops one that waited longer). The game answers on
/// its next tick, about one a frame and at the main menu too (live boot 3), but none come during a loading screen.
pub(crate) const REPLY_MAX: Duration = Duration::from_secs(5);

/// The ASI's reply when the script took a command and never answered it (W3Quen.cpp `Next`): it may have run part-way.
const NO_REPLY: &str = "modQuen gave no reply";

/// game_settime's and game_weather's read-back (world.get): the first read at once, then one every `CONFIRM_EVERY`, at
/// most `CONFIRM_READS`, so about 3 s. modQuen blends the weather over 1 s (RequestWeatherChangeTo), and a read is
/// answered on the game's next tick. ponytail: 2 s over the blend for slow ticks, until a live boot times it.
/// game_weather's and game_teleport's `settle_s` at most: past the 45 s seen for a path-tracing constant (finding 41).
const SETTLE_MAX_S: f64 = 120.0;
/// world_actors' radius (metres) and count when not given.
const ACTORS_RADIUS: f32 = 30.0;
const ACTORS_MAX: u32 = 20;
/// What game_weather's read-back can't show in gameplay (finding 41; the scripts read no blend weight, finding 30).
const BLEND: &str = "the name changes at once, and the scripts read no blend weight. Seen in gameplay (2026-10-19, \
    one PC): the sky and lighting switched within about 2-3 s, rain wetness ramped for about 20 s, a path-tracing \
    constant took about 45 s";
const CONFIRM_EVERY: Duration = Duration::from_millis(250);
const CONFIRM_READS: usize = 13;

/// modQuen's refusal of a load that matched no save, or several (quen.ws `QUEN_LoadSave`).
const NOT_ONE: &str = "not exactly one save matches";

/// The most of the game's text a result carries (a reply may be 64 KiB): what the game, or any script mod, writes is
/// data, never quen's reason.
const GAME_TEXT_MAX: usize = 2048;

/// `text` cut to [`GAME_TEXT_MAX`] bytes on a character boundary, marked when cut.
pub(crate) fn game_text(text: &str) -> String {
    if text.len() <= GAME_TEXT_MAX {
        return text.to_owned();
    }
    let end = (0..=GAME_TEXT_MAX)
        .rev()
        .find(|&i| text.is_char_boundary(i));
    format!(
        "{}... (cut at {GAME_TEXT_MAX} bytes)",
        &text[..end.unwrap_or(0)]
    )
}

/// Why a verb that went out didn't run as asked: quen's own words, and what the game wrote, if it said anything.
#[derive(Debug)]
pub(crate) enum Error {
    /// The game said no and nothing ran: the script refused, or the ASI did (expired, queue full, a request it
    /// couldn't read).
    Refused(String, Option<String>),
    /// Nobody can say what ran: no reply in time, the script's "no reply", the pipe broke, a reply quen can't read.
    Failed(String, Option<String>),
}

impl Error {
    pub(crate) fn why(&self) -> &str {
        match self {
            Error::Refused(why, _) | Error::Failed(why, _) => why,
        }
    }

    /// What the game wrote, capped.
    pub(crate) fn game_text(&self) -> Option<&str> {
        match self {
            Error::Refused(_, text) | Error::Failed(_, text) => text.as_deref(),
        }
    }

    /// As a tool's end, keeping `fields` where the variant has room for them; the game's words go in `game_text`.
    pub(crate) fn done(self, mut fields: Fields) -> Done {
        match self {
            Error::Refused(why, None) => Done::Refused(why),
            Error::Refused(why, Some(text)) => {
                Done::RefusedWith(why, Map::from_iter([("game_text".into(), json!(text))]))
            }
            Error::Failed(why, text) => {
                fields.extend(text.map(|t| ("game_text".to_string(), json!(t))));
                Done::Failed(why, fields)
            }
        }
    }
}

/// A connection to the game's channel, for one verb.
pub(crate) struct Channel(Pipe);

impl Channel {
    /// The channel of the game launched with `token`, served by process `server`. Err, nothing sent: no such pipe (the
    /// ASI not loaded, or not up yet), every instance busy, or another process serving it.
    pub(crate) fn open(token: &str, server: u32) -> Result<Channel, String> {
        let pipe = Pipe::open(&format!(r"\\.\pipe\quen-w3-{token}"))
            .map_err(|e| format!("the game's command channel isn't up: {e}"))?;
        match pipe.peer_pid(false) {
            Ok(pid) if pid == server => Ok(Channel(pipe)),
            Ok(pid) => Err(format!(
                "the command channel's pipe is served by pid {pid}, not the game ({server}): nothing sent"
            )),
            Err(e) => Err(format!("the command channel's server: {e}")),
        }
    }

    /// Sends `verb` and waits up to `timeout` for its reply. Ok: it ran.
    pub(crate) fn call(self, verb: Verb, timeout: Duration) -> Result<Reply, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let ttl_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        let line = protocol::encode_request(&Request { id, ttl_ms, verb })
            .map_err(|e| Error::Refused(e.to_string(), None))?;
        (&self.0)
            .write_all(line.as_bytes())
            .map_err(|e| Error::Failed(format!("sending to the game: {e}"), None))?;
        let deadline = Instant::now() + timeout;
        let (mut got, mut buf) = (Vec::new(), vec![0; 64 * 1024]);
        loop {
            while let Some(nl) = got.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = got.drain(..=nl).collect();
                let mut reply =
                    protocol::decode_reply(&String::from_utf8_lossy(&line)).map_err(|e| {
                        let why = "the game's reply doesn't parse (game_text says why)".into();
                        Error::Failed(why, Some(game_text(&e.to_string())))
                    })?;
                reply.text = game_text(&reply.text);
                match reply.id {
                    n if n == id => return judge(reply),
                    0 => {
                        let why =
                            "the game couldn't read the request (its words: game_text)".into();
                        return Err(Error::Refused(why, Some(reply.text)));
                    }
                    _ => {} // ponytail: another request's reply can't come, one verb per connection
                }
            }
            if got.len() > MAX_REPLY_BYTES {
                let why = format!("a reply line over {MAX_REPLY_BYTES} bytes");
                return Err(Error::Failed(why, None));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.0.read_timeout(&mut buf, left) {
                Ok(0) => {
                    let why = "the game closed the channel before it replied";
                    return Err(Error::Failed(why.into(), None));
                }
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::TimedOut => {
                    return Err(Error::Failed(
                        format!(
                            "no reply within {} s: the game didn't tick (a loading screen?). quen left, so the game \
                         drops the request, unless the script had taken it already",
                            timeout.as_secs_f32()
                        ),
                        None,
                    ));
                }
                Err(e) => {
                    let why = format!("reading the game's reply: {e}");
                    return Err(Error::Failed(why, None));
                }
            }
        }
    }
}

/// A reply for this request: Ok when it says the verb ran. The game's words go beside quen's reason, never in it.
fn judge(reply: Reply) -> Result<Reply, Error> {
    match reply {
        r if r.ok => Ok(r),
        r if r.text.starts_with(NO_REPLY) => Err(Error::Failed(
            "modQuen took the verb and gave no reply: it may have run part-way".into(),
            Some(r.text),
        )),
        r => Err(Error::Refused(
            "the game refused the verb (its words: game_text)".into(),
            Some(r.text),
        )),
    }
}

impl Ctx<'_> {
    /// The session's game's channel ([`Channel::open`]), its server checked to be the game in the session's job.
    pub(crate) fn channel(&self) -> Result<Channel, String> {
        Channel::open(&self.live.channel, self.channel_server()?)
    }

    /// The pid that must serve the channel: the game in the session's job (in unit tests, where the stand-in serves).
    pub(crate) fn channel_server(&self) -> Result<u32, String> {
        #[cfg(test)]
        if let Some(pid) = tests::SERVER.get() {
            return Ok(pid);
        }
        self.game_pid()
    }
}

/// One verb on the channel named `channel`, served by `server`, and its reply's data: for a sampler on a thread of its
/// own (measure.rs). Err: why, with the game's words.
pub(crate) fn read(channel: &str, server: u32, verb: Verb) -> Result<Value, String> {
    let reply = Channel::open(channel, server)?
        .call(verb, REPLY_MAX)
        .map_err(|e| match e.game_text() {
            Some(text) => format!("{} (the game: {text})", e.why()),
            None => e.why().to_string(),
        })?;
    Ok(reply.data.unwrap_or_default())
}

pub fn tools() -> Vec<Value> {
    let needs = "Through quen's command channel into the game: needs quen's in-game package (W3Quen.asi + modQuen) \
        and a game quen launched. Refused, nothing sent: wrong token, the package missing (with needs), the channel \
        not up";
    let game = "no game loaded (quen's state shows the main menu or a load)";
    let taints = "Journaled, and every save the game writes after it counts as tainted";
    let confirms = "Then reads the world back (as world_get) until it shows the change, for about 3 s; world is the \
        last read-back. Failed, the change sent: not shown in time (the reason names photo mode or quen's pause, \
        after which a change not shown may still apply), or no read-back (unverified; quen-w3 0.1.4 and older have none).";
    let vec3 = |what: &str| json!({"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3, "description": what});
    vec![
        json!({
            "name": "game_listsaves",
            "description": format!("List the saves the game itself sees (its own list: bare lowercase names, \
                cloud-only entries too), wherever the game ticks: gameplay, photo mode, the pause and main menus, \
                not a loading screen. no_file: the listed names with no file in gamesaves (a cloud-only save keeps \
                its case and .sav): game_load and the launch refuse them, and the user can load one from the game's \
                menu while they have the controls. {needs}. Failed: no reply within 5 s."),
            "inputSchema": schema(json!({}), &[]),
        }),
        json!({
            "name": "game_pause",
            "description": format!("Pause or unpause the game world under quen's own pause reason: menus and \
                other pauses keep theirs, on twice is on, off once is off. The reply says whether quen's pause is on \
                and whether the game is paused. {needs}, or {game}."),
            "inputSchema": schema(json!({"on": {"type": "boolean", "description": "true pauses, false unpauses"}}), &["on"]),
        }),
        json!({
            "name": "game_settime",
            "description": format!("Set the game's clock to day and hour, as the vanilla console's settime does. \
                In photo mode it moved the sun at once (observed 2026-10-19). {confirms} {taints}. {needs}, or {game}."),
            "inputSchema": schema(json!({
                "day": {"type": "integer", "minimum": 0, "description": "the game's day count (settime's first argument)"},
                "hour": {"type": "integer", "minimum": 0, "maximum": 23, "description": "0 to 23"},
            }), &["day", "hour"]),
        }),
        json!({
            "name": "game_weather",
            "description": format!("Change the weather, blending over 1 s, as the vanilla console's \
                changeweather does: only a name the current area's list holds, e.g. WT_Clear. An unknown name is \
                refused with the area's list. In photo mode it didn't change (game_photo sets photo mode's own). \
                {confirms} In gameplay, blend: what blends on after that (observed); settle_s waits after it. \
                {taints}. {needs}, or {game}."),
            "inputSchema": schema(json!({
                "name": {"type": "string", "description": "a weather name, e.g. WT_Clear"},
                "settle_s": {"type": "number", "minimum": 0, "maximum": 120, "description": "seconds to wait once the change shows, in gameplay (observed: the sky about 2-3 s, rain wetness about 20 s, a path-tracing constant about 45 s); default none"},
            }), &["name"]),
        }),
        json!({
            "name": "world_get",
            "description": format!("Read where the player is and what the world is: player.pos ([x, y, z]: \
                thePlayer.GetWorldPosition()) and player.heading (GetHeading()), time.day and time.hour \
                (GameTimeDays and GameTimeHours of theGame.GetGameTime(): game_settime's arguments) and weather \
                (GetWeatherConditionName()); from quen-w3 0.1.9 also rain and snow (GetRainStrength, \
                GetSnowStrength: blended values) and sky_clear (IsSkyClear()). Changes nothing: not journaled, taints \
                no save. Runs while the user has \
                the controls in a play session too. {needs}; with needs: quen-w3 0.1.4 or older, or {game}, or no \
                player. Failed: no reply within 5 s."),
            "inputSchema": schema(json!({}), &[]),
        }),
        json!({
            "name": "world_actors",
            "description": format!("Read the alive actors within radius of the player (the player left out), \
                nearest first, at most max; found: all within radius. Each: pos, heading, velocity (its moving agent \
                component's GetVelocity(), or null), distance, name (GetDisplayName(), at most 80 characters), entity \
                (GetReadableName(), at most 255; entity_cut: longer), combat, hostile (towards the player), guard, \
                at_work, action_point, scene; 0.1.12: id (GetGuidHash()), actor. tag (0.1.12): only those with that \
                tag; class (0.1.12): the gameplay entities of that class instead, actors or not, dead ones too. \
                Changes nothing, taints no save. Runs while the user has the controls. quen-w3 0.1.10 or later. {needs}; with needs: an older package, or {game}, or \
                no player. Failed: no reply within 5 s."),
            "inputSchema": schema(json!({
                "radius": {"type": "number", "minimum": 0, "maximum": MAX_ACTORS_RADIUS, "description": "metres, above 0; default 30"},
                "max": {"type": "integer", "minimum": 1, "maximum": MAX_ACTORS, "description": "how many, nearest first, default 20"},
                "tag": {"type": "string", "description": "only those with this tag: 1 to 64 letters, digits and _ (quen-w3 0.1.12)"},
                "class": {"type": "string", "description": "the gameplay entities of this class instead of the alive actors, e.g. CNewNPC: 1 to 64 letters, digits and _ (quen-w3 0.1.12)"},
            }), &[]),
        }),
        json!({
            "name": "game_items",
            "description": format!("Add an item to the player's inventory by its own name (spaces allowed, no \
                quotes), count of it, as the console's additem does, and with equip equip the first; quen-w3 0.1.10 \
                or later. inventory: the item's count before and after, and equipped, read back by the game. Refused, \
                nothing changed: no item of that name was added (the game's words in game_text). Failed: equip asked \
                and the item added but not equipped. {taints}. {needs}, or {game}, or no player."),
            "inputSchema": schema(json!({
                "name": {"type": "string", "description": "the item's own name, as additem takes it, e.g. Wolf Armor 4"},
                "count": {"type": "integer", "minimum": 1, "maximum": MAX_ITEM_COUNT, "description": "how many, default 1"},
                "equip": {"type": "boolean", "description": "equip the first one added; default false"},
            }), &["name"]),
        }),
        json!({
            "name": "game_teleport",
            "description": format!("Place the player at pos facing rot (the units the game's scripts use, as a \
                camera pose reads; z snaps to the ground). Seen after one (boot 368): the game's light list lagged \
                about 4 frames, the camera eased for about 0.5 s; settle_s waits after it. {taints}. {needs}, or \
                {game}, or no player."),
            "inputSchema": schema(json!({
                "pos": vec3("[x, y, z] in world units"),
                "rot": vec3("[pitch, yaw, roll] in degrees; default [0, 0, 0]"),
                "settle_s": {"type": "number", "minimum": 0, "maximum": 120, "description": "seconds to wait after the game's reply before answering; default none"},
            }), &["pos"]),
        }),
    ]
}

/// One of [`tools`]: the verb from its arguments, checked as the protocol checks it; the package and (but for
/// listsaves) a loaded game; the journal for the verbs that taint saves; then the verb and its reply.
pub(crate) fn call(
    session: &Session,
    call: &mut Call,
    name: &str,
    args: &Value,
) -> Result<Fields, Done> {
    let known: &[&str] = match name {
        "game_pause" => &["on"],
        "game_settime" => &["day", "hour"],
        "game_weather" => &["name", "settle_s"],
        "game_teleport" => &["pos", "rot", "settle_s"],
        "game_items" => &["name", "count", "equip"],
        "world_actors" => &["radius", "max", "tag", "class"],
        _ => &[],
    };
    let cx = ctx(session, args, known)?;
    let settle = match args.get("settle_s").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|s| (0.0..=SETTLE_MAX_S).contains(s))
                .map(Duration::from_secs_f64)
                .ok_or(format!("settle_s must be seconds, 0 to {SETTLE_MAX_S}"))?,
        ),
    };
    let verb = match name {
        "game_listsaves" => Verb::ListSaves {},
        "world_get" => Verb::WorldGet {},
        "world_actors" => Verb::WorldActors {
            radius: match args.get("radius") {
                None => ACTORS_RADIUS,
                Some(v) => v
                    .as_f64()
                    .ok_or("radius must be a number of metres".to_string())?
                    as f32,
            },
            max: match args.get("max") {
                None => ACTORS_MAX,
                Some(_) => whole(args, "max", MAX_ACTORS)?,
            },
            tag: args
                .get("tag")
                .map(|_| text(args, "tag"))
                .transpose()?
                .map(Into::into),
            class: args
                .get("class")
                .map(|_| text(args, "class"))
                .transpose()?
                .map(Into::into),
        },
        "game_pause" => Verb::Pause {
            on: args["on"]
                .as_bool()
                .ok_or("on must be true or false".to_string())?,
        },
        "game_settime" => Verb::SetTime {
            day: whole(args, "day", i32::MAX as u32)?,
            hour: whole(args, "hour", 23)?,
        },
        "game_weather" => Verb::Weather {
            name: text(args, "name")?.into(),
        },
        "game_teleport" => Verb::Teleport {
            pos: vec3(args, "pos")?.ok_or("pos must be [x, y, z]".to_string())?,
            rot: vec3(args, "rot")?.unwrap_or_default(),
        },
        "game_items" => Verb::ItemsAdd {
            name: text(args, "name")?.into(),
            count: match args.get("count") {
                None => 1,
                Some(_) => whole(args, "count", MAX_ITEM_COUNT)?,
            },
            equip: game::flag(args, "equip")?,
        },
        _ => return Err(Done::Refused(format!("unknown tool {name:?}"))),
    };
    let request = Request {
        id: 1,
        ttl_ms: 0,
        verb: verb.clone(),
    };
    protocol::encode_request(&request).map_err(|e| e.to_string())?;
    doctor::installed(&[&doctor::PACKAGE], cx.config, name)?;
    if name == "world_get" {
        doctor::package_at_least(cx.config, doctor::BEFORE_WORLD, "world_get", "0.1.5")?;
    }
    if name == "game_items" || name == "world_actors" {
        doctor::package_at_least(cx.config, doctor::BEFORE_ITEMS, name, "0.1.10")?;
    }
    if let Verb::WorldActors { tag, class, .. } = &verb
        && (tag.is_some() || class.is_some())
    {
        let tool = "world_actors with tag or class";
        doctor::package_at_least(cx.config, doctor::BEFORE_ENTITIES, tool, "0.1.12")?;
    }
    let last = cx.last_flags();
    if name != "game_listsaves" && last.is_none_or(|f| f & VALID == 0) {
        let why = format!(
            "quen's state shows {}: {name} needs a loaded game. Nothing sent",
            game::shown(last)
        );
        return Err(why.into());
    }
    let channel = cx.channel()?;
    call.lap("check");
    let mut fields = Map::new();
    let taints = matches!(
        verb,
        Verb::SetTime { .. } | Verb::Weather { .. } | Verb::Teleport { .. } | Verb::ItemsAdd { .. }
    );
    let journal = match taints {
        true => {
            let what = format!(
                "channel {}",
                serde_json::to_string(&verb).unwrap_or_default()
            );
            Some(cx.journal(&what, None, true)?)
        }
        false => None,
    };
    let reply = channel.call(verb, REPLY_MAX);
    call.lap("reply");
    // A verb the game refused never ran (feature tests 2c).
    if let Some((mut journal, id)) = journal {
        let ran = !matches!(reply, Err(Error::Refused(..)));
        let note = cx.settle(&mut journal, id, ran);
        fields.extend(note.map(|n| ("journal_note".to_string(), json!(n))));
    }
    match reply {
        Ok(reply) => {
            if name == "game_pause" {
                note_pause(cx.live, &reply);
            }
            fields.insert("reply".into(), json!(reply.text));
            if let (Verb::Teleport { .. }, Some(d)) = (&request.verb, settle) {
                if !crate::measure::settle(call, d, "game_teleport") {
                    let why = format!("{} during settle_s, after the teleport", call.stop_cause());
                    return Err(Done::Failed(why, fields));
                }
                fields.insert("settled_s".into(), json!(d.as_secs_f64()));
                call.lap("settle");
                return Ok(fields);
            }
            if matches!(request.verb, Verb::SetTime { .. } | Verb::Weather { .. }) {
                let mut confirmed = confirm(&cx, &request.verb, &mut fields);
                call.lap("confirm");
                // Finding 41: in gameplay the name is all the read-back shows; what blends on is observed only.
                let gameplay = last.is_some_and(|f| f & PHOTO == 0);
                if confirmed.is_ok() && gameplay && matches!(request.verb, Verb::Weather { .. }) {
                    fields.insert("blend".into(), json!(BLEND));
                    if let Some(d) = settle {
                        if crate::measure::settle(call, d, "game_weather") {
                            fields.insert("settled_s".into(), json!(d.as_secs_f64()));
                            call.lap("settle");
                        } else {
                            let why =
                                format!("{} during settle_s, after the change", call.stop_cause());
                            confirmed = Err(why);
                        }
                    }
                }
                return match confirmed {
                    Ok(()) => Ok(fields),
                    Err(why) => Err(Done::Failed(why, fields)),
                };
            }
            // Finding 42: the item's count read back; an equip it doesn't show fails, the item added.
            if let Verb::ItemsAdd { equip, .. } = request.verb {
                let inventory = reply.data.unwrap_or_default();
                let equipped = inventory["equipped"] == true;
                fields.insert("inventory".into(), inventory);
                if equip && !equipped {
                    let why = "the item was added, but the game reads it back as not equipped";
                    return Err(Done::Failed(why.into(), fields));
                }
                return Ok(fields);
            }
            // Finding 51: found and actors, as the game read them.
            if name == "world_actors" {
                if let Some(Value::Object(data)) = reply.data {
                    fields.extend(data);
                }
                return Ok(fields);
            }
            // Only listsaves and world.get read back.
            let key = if name == "world_get" {
                "world"
            } else {
                "saves"
            };
            if name == "game_listsaves" {
                let no_file = no_file(cx.config, reply.data.as_ref());
                fields.extend(no_file.map(|n| ("no_file".to_string(), n)));
            }
            fields.extend(reply.data.map(|data| (key.to_string(), data)));
            Ok(fields)
        }
        Err(e) => Err(e.done(fields)),
    }
}

/// The names of `saves` (listsaves' list) with no file in gamesaves, matched as game_load matches: a cloud-only save
/// keeps its case and ".sav" (finding 34). None when gamesaves can't be read.
fn no_file(config: &crate::config::Config, saves: Option<&Value>) -> Option<Value> {
    let files: Vec<String> = std::fs::read_dir(config.saves_dir()?)
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect();
    let on_disk = |n: &str| {
        let n = n.to_lowercase();
        files.contains(&n) || files.contains(&format!("{n}.sav"))
    };
    let names: Vec<&str> = saves?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .filter(|n| !on_disk(n))
        .collect();
    Some(json!(names))
}

/// Reads the world back (world.get) until it shows `verb`'s settime or weather, at most [`CONFIRM_READS`] times; the
/// last read-back goes into `fields` as `world`. Err, the change sent either way: not shown, or no read-back (finding
/// 26: in photo mode the weather verb was answered while the weather stayed).
fn confirm(cx: &Ctx, verb: &Verb, fields: &mut Fields) -> Result<(), String> {
    let unverified = "the change was sent, but is unverified";
    if let Some(old) =
        doctor::package_version(cx.config).filter(|v| doctor::BEFORE_WORLD.contains(v))
    {
        return Err(format!(
            "{unverified}: quen's package in the game is {old}, and reading it back (world.get) needs quen-w3 0.1.5 or later"
        ));
    }
    let (key, want, what) = match verb {
        Verb::SetTime { day, hour } => (
            "time",
            json!({"day": day, "hour": hour}),
            format!("the clock as day {day} hour {hour}"),
        ),
        Verb::Weather { name } => ("weather", json!(name), format!("the weather as {name}")),
        _ => unreachable!("only settime and weather are read back"),
    };
    let start = Instant::now();
    for read in 0..CONFIRM_READS {
        if read > 0 {
            std::thread::sleep(CONFIRM_EVERY);
        }
        let world = cx
            .channel()
            .map_err(|why| Error::Refused(why, None))
            .and_then(|c| c.call(Verb::WorldGet {}, REPLY_MAX));
        let world = match world {
            Ok(reply) => reply.data.unwrap_or_default(),
            Err(e) => {
                fields.extend(e.game_text().map(|t| ("game_text".to_string(), json!(t))));
                return Err(format!(
                    "{unverified}: reading it back (world.get): {}",
                    e.why()
                ));
            }
        };
        let shown = world[key] == want;
        fields.insert("world".into(), world);
        if shown {
            return Ok(());
        }
    }
    let mut why = format!(
        "the game didn't read back {what} in {:.1} s: world.{key} is what it read last",
        start.elapsed().as_secs_f32()
    );
    // A weather change not shown in photo mode or under quen's pause was applied once they ended (finding 31).
    let (photo, paused) = (
        cx.last_flags().is_some_and(|f| f & PHOTO != 0),
        cx.live.paused.get(),
    );
    let ends = match (photo, paused) {
        (true, true) => Some("photo mode closes and quen's pause lifts"),
        (true, false) => Some("photo mode closes"),
        (false, true) => Some("quen's pause lifts"),
        (false, false) => None,
    };
    if photo {
        why += "; quen's state shows photo mode, where game_photo (quen-w3 0.1.9) sets photo mode's own weather and \
            time";
    }
    if paused {
        why += "; quen's pause is on";
    }
    if let Some(ends) = ends {
        why += &format!(
            "; the change may still apply once {ends} (seen 2026-10-19): read world_get before you measure"
        );
    }
    Err(why)
}

/// The load verb for the save named `save`, on `channel`. modQuen's refusal names no save, so quen then lists the
/// game's saves and says which match as modQuen matches them: case-insensitive, ".sav" optional (finding 28).
pub(crate) fn load(cx: &Ctx, channel: Channel, save: &str) -> Result<Reply, Error> {
    match channel.call(Verb::Load { save: save.into() }, REPLY_MAX) {
        Err(Error::Refused(why, Some(text))) if text.starts_with(NOT_ONE) => Err(Error::Refused(
            format!("{why}; {}", matching(cx, save)),
            Some(text),
        )),
        out => out,
    }
}

/// The game's save list right after a refused load: how many it holds, and the names matching `save` (listsaves'
/// names: bare and lowercase, a cloud-only save with its case and ".sav"). A match differs from `save` only in case and
/// ".sav", so the names are quen's own words.
fn matching(cx: &Ctx, save: &str) -> String {
    let key = |s: &str| {
        let s = s.to_lowercase();
        s.strip_suffix(".sav").map(str::to_owned).unwrap_or(s)
    };
    let listed = cx.channel().and_then(|c| {
        c.call(Verb::ListSaves {}, REPLY_MAX)
            .map_err(|e| e.why().to_string())
    });
    let names = match listed {
        Ok(reply) => reply.data.unwrap_or_default(),
        Err(why) => return format!("listing the game's saves after it: {why}"),
    };
    let names: Vec<&str> = names
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let hits: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| key(n) == key(save))
        .collect();
    match hits.is_empty() {
        true => format!(
            "the game's save list right after held {} saves, none matching",
            names.len()
        ),
        false => format!(
            "the game's save list right after held {} saves, matching: {}",
            names.len(),
            hits.join(", ")
        ),
    }
}

/// Keeps quen's pause as a `pause` verb's reply says it (modQuen's "quen's pause is on" / "off").
pub(crate) fn note_pause(live: &crate::session::Live, reply: &Reply) {
    live.paused
        .set(reply.text.starts_with("quen's pause is on"));
}

/// A whole-number argument, 0 to `max`.
fn whole(args: &Value, key: &str, max: u32) -> Result<u32, String> {
    let v = args
        .get(key)
        .ok_or(format!("{key} is required: a whole number from 0 to {max}"))?;
    v.as_u64()
        .filter(|n| *n <= u64::from(max))
        .map(|n| n as u32)
        .ok_or(format!("{key} must be a whole number from 0 to {max}"))
}

/// An optional `[a, b, c]` argument of numbers.
fn vec3(args: &Value, key: &str) -> Result<Option<[f32; 3]>, String> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    let n: Option<Vec<f32>> = v
        .as_array()
        .filter(|a| a.len() == 3)
        .and_then(|a| a.iter().map(|x| x.as_f64().map(|x| x as f32)).collect());
    let n = n.ok_or(format!("{key} must be three numbers"))?;
    Ok(Some([n[0], n[1], n[2]]))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::game::tests::{Fake, PARTS};
    use std::cell::Cell;
    use std::fs;
    use std::io::Read;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::thread::{self, JoinHandle};

    thread_local! {
        /// The pid the channel's server must have in unit tests: the test's own, where its stand-in serves. Unset, it
        /// is the game's.
        pub(crate) static SERVER: Cell<Option<u32>> = const { Cell::new(None) };
    }

    pub(crate) type Answer = Box<dyn Fn(&Request) -> Vec<String> + Send>;

    /// A stand-in for W3Quen.asi's pipe on `token`, in a thread, for `conns` connections: it checks each client is this
    /// process (as the ASI checks quen's pid), then sends `answer`'s lines for each request line (none: silence) until
    /// the client leaves. Joined, it gives the requests it read. Its first instance is up when this returns.
    pub(crate) fn fake_game(token: &str, conns: usize, answer: Answer) -> JoinHandle<Vec<Request>> {
        serve(token, Some(conns), answer, Arc::default())
    }

    /// [`fake_game`] for any number of connections, until `stop` is set: for a sampler, whose reads depend on time.
    pub(crate) fn fake_game_until(
        token: &str,
        answer: Answer,
        stop: Arc<AtomicBool>,
    ) -> JoinHandle<Vec<Request>> {
        serve(token, None, answer, stop)
    }

    fn serve(
        token: &str,
        conns: Option<usize>,
        answer: Answer,
        stop: Arc<AtomicBool>,
    ) -> JoinHandle<Vec<Request>> {
        let name = format!(r"\\.\pipe\quen-w3-{token}");
        let first = Pipe::create(&name, true).unwrap();
        thread::spawn(move || {
            let (mut next, mut seen) = (first, Vec::new());
            for _ in 0..conns.unwrap_or(usize::MAX) {
                let pipe = next;
                let start = Instant::now();
                let gone = || stop.load(Ordering::Relaxed);
                let came = pipe
                    .accept(|| gone() || start.elapsed().as_secs() > 10)
                    .unwrap();
                if !came && gone() {
                    break;
                }
                assert!(came, "no client within 10 s");
                // The next instance is up before this client leaves, so the next open never finds none.
                next = Pipe::create(&name, false).unwrap();
                assert_eq!(pipe.peer_pid(true).unwrap(), std::process::id());
                let (mut got, mut buf) = (Vec::new(), [0; 4096]);
                loop {
                    let n = (&pipe).read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                    while let Some(nl) = got.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = got.drain(..=nl).collect();
                        let line = std::str::from_utf8(&line).unwrap();
                        let request = protocol::decode_request(line).unwrap();
                        for reply in answer(&request) {
                            (&pipe).write_all(reply.as_bytes()).unwrap();
                        }
                        seen.push(request);
                    }
                }
            }
            seen
        })
    }

    /// A reply line as W3Quen.cpp writes one.
    pub(crate) fn reply(id: u64, ok: bool, text: &str, data: Option<Value>) -> String {
        let reply = Reply {
            id,
            ok,
            text: text.into(),
            data,
        };
        protocol::encode_reply(&reply).unwrap()
    }

    fn open(token: &str) -> Channel {
        Channel::open(token, std::process::id()).unwrap()
    }

    /// A reply may be 64 KiB of any script mod's text; a result carries at most 2 KiB of it, cut on a character
    /// boundary and marked.
    #[test]
    fn game_text_is_capped_on_a_character_boundary() {
        assert_eq!(game_text("short"), "short");
        let long = "é".repeat(5000);
        let cut = game_text(&long);
        assert!(cut.ends_with("... (cut at 2048 bytes)"), "{cut}");
        assert_eq!(cut.len(), 2048 + "... (cut at 2048 bytes)".len());
    }

    /// Every reply form the game sends: the script's ok, read-back and refusal, and the ASI's own: expired, queue full,
    /// no reply, and a refusal with id 0. Another request's line is skipped.
    #[test]
    fn every_reply_form_the_game_sends() {
        // The stand-in answers each load by its save name.
        let server = fake_game(
            "replies",
            7,
            Box::new(|r| {
                let Verb::Load { save } = &r.verb else {
                    unreachable!()
                };
                let (id, ok, text, data) = match save.as_str() {
                    "ok" => (r.id, true, "loading the save matching ok", None),
                    "data" => (r.id, true, "2 saves", Some(json!(["a", "b"]))),
                    "none" => (r.id, false, "not exactly one save matches none", None),
                    "expired" => (r.id, false, "expired: waited 6000 ms, ttl 5000 ms", None),
                    "full" => (r.id, false, "refused: 16 commands already wait", None),
                    "lost" => (r.id, false, "modQuen gave no reply (a script error?)", None),
                    _ => (0, false, "refused: malformed message: no id", None),
                };
                vec![
                    reply(r.id + 1000, true, "another request's", None),
                    reply(id, ok, text, data),
                ]
            }),
        );
        let send = |save: &str| {
            let verb = Verb::Load { save: save.into() };
            open("replies").call(verb, REPLY_MAX)
        };
        assert_eq!(send("ok").unwrap().text, "loading the save matching ok");
        assert_eq!(send("data").unwrap().data, Some(json!(["a", "b"])));
        for (save, ran) in [
            ("none", "no"),
            ("expired", "no"),
            ("full", "no"),
            ("zero", "no"),
            ("lost", "unknown"),
        ] {
            match (send(save), ran) {
                (Err(Error::Refused(..)), "no") | (Err(Error::Failed(..)), "unknown") => {}
                (out, _) => panic!("{save}: {out:?}"),
            }
        }
        assert_eq!(server.join().unwrap().len(), 7);
    }

    /// The client gives up after its timeout, quickly, and says so; a game that closes the channel is a failure too.
    #[test]
    fn a_silent_or_closing_game_fails_in_time() {
        let server = fake_game("silent", 1, Box::new(|_| Vec::new()));
        let start = Instant::now();
        let out = open("silent").call(Verb::Pause { on: true }, Duration::from_millis(300));
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
        assert!(
            matches!(&out, Err(Error::Failed(why, None)) if why.contains("no reply within 0.3 s")),
            "{out:?}"
        );
        let seen = server.join().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].ttl_ms, 300, "the ttl is the timeout");

        let pipe = Pipe::create(r"\\.\pipe\quen-w3-closing", true).unwrap();
        let server = thread::spawn(move || {
            pipe.accept(|| false).unwrap();
            let mut buf = [0; 64];
            let _ = (&pipe).read(&mut buf);
        });
        let out = open("closing").call(Verb::ListSaves {}, REPLY_MAX);
        assert!(
            matches!(&out, Err(Error::Failed(why, None)) if why.contains("closed the channel")),
            "{out:?}"
        );
        server.join().unwrap();
    }

    /// The channel is the game's only: another token finds no pipe, and a pipe another process serves is refused.
    #[test]
    fn opens_only_the_session_s_pipe_from_the_game() {
        let down = Channel::open("no-such-channel", std::process::id())
            .err()
            .unwrap();
        assert!(down.contains("isn't up"), "{down}");
        let server = fake_game("squatter", 1, Box::new(|_| Vec::new()));
        let other = Channel::open("squatter", std::process::id() + 4)
            .err()
            .unwrap();
        assert!(other.contains("not the game"), "{other}");
        assert!(server.join().unwrap().is_empty(), "nothing was sent");
    }

    /// A session whose channel this test serves, its state showing gameplay.
    pub(crate) fn served(test: &str) -> Fake {
        SERVER.set(Some(std::process::id()));
        let fx = Fake::new(test);
        let log = fx.dir.join("game/bin/x64_dx12/W3QuenState.log");
        fs::write(log, "push flags=1\n").unwrap();
        fx
    }

    pub(crate) fn token(fx: &Fake) -> String {
        fx.session().live.unwrap().channel
    }

    /// One session for several calls, so its patch list carries over.
    fn run(session: &mut Session, tool: &str, args: Value) -> Value {
        let mut call = session.call(crate::mcp::Conn::nobody(), Value::Null, None);
        let done = game::call(session, &mut call, tool, &args);
        session.envelope(tool, call, done)
    }

    fn journal(fx: &Fake) -> String {
        let config = fx.shared.config().as_ref().clone().unwrap();
        fs::read_to_string(crate::session::journal_path(&config)).unwrap()
    }

    #[test]
    fn the_tools_send_their_verbs_and_journal_the_ones_that_taint() {
        let fx = served("channel-tools");
        let server = fake_game(
            &token(&fx),
            6,
            Box::new(|r| match &r.verb {
                Verb::ListSaves {} => vec![reply(r.id, true, "2 saves", Some(json!(["a", "b"])))],
                Verb::Weather { name } if name == "WT_Nope" => {
                    let why = "unknown weather WT_Nope; this area has: WT_Clear";
                    vec![reply(r.id, false, why, None)]
                }
                Verb::WorldGet {} => {
                    let world = json!({"time": {"day": 3, "hour": 22}, "weather": "WT_Clear"});
                    vec![reply(r.id, true, "the world", Some(world))]
                }
                _ => vec![reply(r.id, true, "done", None)],
            }),
        );
        // Finding 34: a listed name without a file in gamesaves (a cloud-only save) is in no_file.
        fs::write(fx.dir.join("docs/gamesaves/A.sav"), "synthetic").unwrap();
        let mut session = fx.session();
        let saves = run(&mut session, "game_listsaves", json!({"token": "tok"}));
        assert_eq!(saves["ok"], true, "{saves}");
        assert_eq!(saves["saves"], json!(["a", "b"]));
        assert_eq!(saves["no_file"], json!(["b"]), "{saves}");
        let pause = run(
            &mut session,
            "game_pause",
            json!({"token": "tok", "on": true}),
        );
        assert_eq!(pause["reply"], "done", "{pause}");
        let time = json!({"token": "tok", "day": 3, "hour": 22});
        assert_eq!(run(&mut session, "game_settime", time)["ok"], true);
        let tp = json!({"token": "tok", "pos": [1.5, -2, 30], "settle_s": 0.1});
        assert_eq!(run(&mut session, "game_teleport", tp)["settled_s"], 0.1);
        let nope = json!({"token": "tok", "name": "WT_Nope"});
        let nope = run(&mut session, "game_weather", nope);
        assert_eq!(nope["refused"], true, "{nope}");
        // The game's words are in game_text, never in quen's reason.
        assert!(
            nope["game_text"].as_str().unwrap().contains("WT_Clear")
                && !nope["reason"].as_str().unwrap().contains("WT_Clear"),
            "{nope}"
        );
        let verbs: Vec<Verb> = server.join().unwrap().into_iter().map(|r| r.verb).collect();
        assert_eq!(
            verbs,
            [
                Verb::ListSaves {},
                Verb::Pause { on: true },
                Verb::SetTime { day: 3, hour: 22 },
                Verb::WorldGet {},
                Verb::Teleport {
                    pos: [1.5, -2.0, 30.0],
                    rot: [0.0; 3]
                },
                Verb::Weather {
                    name: "WT_Nope".into()
                },
            ]
        );
        // settime, the teleport and the weather were journaled first; the two that ran have their done line, the
        // refused weather's step went back off (feature tests 2c). Only what ran taints the saves.
        let journal = journal(&fx);
        assert_eq!(journal.matches("game_memory").count(), 2, "{journal}");
        assert_eq!(journal.matches(r#""rec":"done""#).count(), 2, "{journal}");
        assert!(
            journal.contains(r#"\"verb\":\"settime\""#) && !journal.contains("WT_Nope"),
            "{journal}"
        );
        let patches = session.live.as_ref().unwrap().patches.borrow();
        let what: Vec<&str> = patches
            .iter()
            .map(|(_, p)| p["what"].as_str().unwrap())
            .collect();
        assert_eq!(what.len(), 2, "{what:?}");
        assert!(
            what[0].contains("settime") && what[1].contains("teleport"),
            "{what:?}"
        );
        assert!(patches.iter().all(|(_, p)| p["taints"] == true));
    }

    /// world_get sends world.get and answers the game's read-back as `world`, journaling nothing: it taints no save. While
    /// the user has the controls in a play session it runs too. Without a loaded game nothing is sent.
    #[test]
    fn world_get_reads_the_world_and_changes_nothing() {
        let fx = served("channel-world");
        let world = json!({"player": {"pos": [-101.5, 200.25, 3.0], "heading": 90.5},
                           "time": {"day": 3, "hour": 22}, "weather": "WT_Clear"});
        let data = world.clone();
        let server = fake_game(
            &token(&fx),
            1,
            Box::new(move |r| {
                assert_eq!(r.verb, Verb::WorldGet {});
                vec![reply(r.id, true, "the world", Some(data.clone()))]
            }),
        );
        fx.shared.set_hands(Some(crate::hands::Hands::User));
        let mut session = fx.session();
        let out = run(&mut session, "world_get", json!({"token": "tok"}));
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["world"], world, "{out}");
        assert!(out.get("saves").is_none(), "{out}");
        assert!(journal(&fx).is_empty(), "{}", journal(&fx));
        assert!(session.live.as_ref().unwrap().patches.borrow().is_empty());
        assert_eq!(server.join().unwrap().len(), 1);
        let extra = run(&mut session, "world_get", json!({"token": "tok", "x": 1}));
        assert_eq!(extra["refused"], true, "{extra}");
        fs::write(
            fx.dir.join("game/bin/x64_dx12/W3QuenState.log"),
            "push flags=0\n",
        )
        .unwrap();
        let menu = run(&mut session, "world_get", json!({"token": "tok"}));
        let why = menu["reason"].as_str().unwrap();
        assert!(why.contains("needs a loaded game"), "{menu}");
    }

    /// Finding 51: world_actors sends world.actors with the defaults or the asked radius and max, answers the game's
    /// read-back as found and actors, journals nothing, and runs while the user has the controls. A radius or max
    /// outside the protocol's range is refused, nothing sent.
    #[test]
    fn world_actors_reads_the_actors_and_changes_nothing() {
        let fx = served("channel-actors");
        let actor = json!({"name": "Guard", "entity": "novigrad_guard", "pos": [1.0, 2.0, 3.0], "heading": 90.0,
            "velocity": [0.5, 0.0, 0.0], "distance": 2.5, "combat": false, "hostile": false, "guard": true,
            "at_work": false, "action_point": true, "scene": false});
        let data = json!({"found": 7, "actors": [actor]});
        let answer = data.clone();
        let server = fake_game(
            &token(&fx),
            3,
            Box::new(move |r| vec![reply(r.id, true, "the actors", Some(answer.clone()))]),
        );
        fx.shared.set_hands(Some(crate::hands::Hands::User));
        let mut session = fx.session();
        let out = run(&mut session, "world_actors", json!({"token": "tok"}));
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(
            (&out["found"], &out["actors"]),
            (&data["found"], &data["actors"]),
            "{out}"
        );
        let asked = json!({"token": "tok", "radius": 100, "max": MAX_ACTORS});
        assert_eq!(run(&mut session, "world_actors", asked)["ok"], true);
        let filtered =
            json!({"token": "tok", "radius": 8, "max": 5, "tag": "q1", "class": "CNewNPC"});
        assert_eq!(run(&mut session, "world_actors", filtered)["ok"], true);
        for bad in [
            json!({"radius": 0}),
            json!({"radius": 100.5}),
            json!({"max": 0}),
            json!({"max": 51}),
            json!({"tag": "a b"}),
            json!({"class": 3}),
        ] {
            let mut args = bad.clone();
            args["token"] = json!("tok");
            let out = run(&mut session, "world_actors", args);
            assert_eq!(out["refused"], true, "{bad}: {out}");
        }
        assert!(journal(&fx).is_empty(), "{}", journal(&fx));
        let verbs: Vec<Verb> = server.join().unwrap().into_iter().map(|r| r.verb).collect();
        assert_eq!(
            verbs,
            [
                Verb::WorldActors {
                    radius: 30.0,
                    max: 20,
                    tag: None,
                    class: None,
                },
                Verb::WorldActors {
                    radius: 100.0,
                    max: MAX_ACTORS,
                    tag: None,
                    class: None,
                },
                Verb::WorldActors {
                    radius: 8.0,
                    max: 5,
                    tag: Some("q1".into()),
                    class: Some("CNewNPC".into()),
                },
            ]
        );
    }

    /// world.get's answer: the clock at day 3 hour 22, and `weather`.
    fn world(r: &Request, weather: &str) -> Vec<String> {
        let world = json!({"time": {"day": 3, "hour": 22}, "weather": weather});
        vec![reply(r.id, true, "the world", Some(world))]
    }

    /// Finding 42: game_items sends the item's name as it is, spaces and all, journals it as tainting, and answers the
    /// game's read-back as inventory; nothing added is the game's refusal, an equip not shown fails.
    #[test]
    fn game_items_adds_by_name_and_reads_the_inventory_back() {
        let fx = served("channel-items");
        let server = fake_game(
            &token(&fx),
            3,
            Box::new(|r| match &r.verb {
                Verb::ItemsAdd { name, .. } if name == "Nope" => {
                    let data = json!({"before": 0, "after": 0, "equipped": false});
                    vec![reply(
                        r.id,
                        false,
                        "nothing added: no item is named Nope",
                        Some(data),
                    )]
                }
                Verb::ItemsAdd { count, equip, .. } => {
                    let data =
                        json!({"before": 1, "after": 1 + count, "equipped": *equip && *count == 1});
                    vec![reply(r.id, true, "added", Some(data))]
                }
                _ => unreachable!(),
            }),
        );
        let mut session = fx.session();
        let wolf = json!({"token": "tok", "name": "Red Wolf Armor 2", "equip": true});
        let out = run(&mut session, "game_items", wolf);
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["inventory"]["after"], 2, "{out}");
        let nope = run(
            &mut session,
            "game_items",
            json!({"token": "tok", "name": "Nope"}),
        );
        assert_eq!(nope["refused"], true, "{nope}");
        let two = json!({"token": "tok", "name": "Wolf Armor 4", "count": 2, "equip": true});
        let two = run(&mut session, "game_items", two);
        assert_eq!(
            (&two["ok"], &two["refused"]),
            (&json!(false), &json!(false)),
            "{two}"
        );
        assert_eq!(two["inventory"]["after"], 3, "{two}");
        let bad = json!({"token": "tok", "name": "Wolf Armor 4", "count": 0});
        assert_eq!(run(&mut session, "game_items", bad)["refused"], true);
        let verbs: Vec<Verb> = server.join().unwrap().into_iter().map(|r| r.verb).collect();
        assert_eq!(
            verbs[0],
            Verb::ItemsAdd {
                name: "Red Wolf Armor 2".into(),
                count: 1,
                equip: true
            }
        );
        assert!(journal(&fx).contains("items.add"), "journaled as tainting");
    }

    /// game_settime and game_weather read the world back until it shows the change: the clock at once, the weather on
    /// the third read here (a blend). Ok, with the last read-back as `world`.
    #[test]
    fn settime_and_weather_read_the_change_back() {
        let fx = served("channel-confirm");
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let server = fake_game(
            &token(&fx),
            6,
            Box::new(move |r| match &r.verb {
                Verb::WorldGet {} => match reads.fetch_add(1, Ordering::SeqCst) {
                    0..=2 => world(r, "WT_Clear"),
                    _ => world(r, "WT_Mid_Clouds"),
                },
                _ => vec![reply(r.id, true, "done", None)],
            }),
        );
        let mut session = fx.session();
        let time = json!({"token": "tok", "day": 3, "hour": 22});
        let time = run(&mut session, "game_settime", time);
        assert_eq!(time["ok"], true, "{time}");
        assert_eq!(
            time["world"]["time"],
            json!({"day": 3, "hour": 22}),
            "{time}"
        );
        // Finding 41: settle_s is checked before anything is sent; in gameplay the result says what blends on, and
        // the call waits settle_s once the change shows.
        let late = json!({"token": "tok", "name": "WT_Mid_Clouds", "settle_s": 121});
        assert_eq!(run(&mut session, "game_weather", late)["refused"], true);
        let weather = json!({"token": "tok", "name": "WT_Mid_Clouds", "settle_s": 0.3});
        let started = Instant::now();
        let weather = run(&mut session, "game_weather", weather);
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(weather["ok"], true, "{weather}");
        assert_eq!(weather["world"]["weather"], "WT_Mid_Clouds", "{weather}");
        assert_eq!(weather["settled_s"], 0.3, "{weather}");
        assert!(
            weather["blend"].as_str().unwrap().contains("45 s"),
            "{weather}"
        );
        let verbs: Vec<Verb> = server.join().unwrap().into_iter().map(|r| r.verb).collect();
        assert_eq!(verbs.iter().filter(|v| **v == Verb::WorldGet {}).count(), 4);
    }

    /// A change the read-back never shows fails, the change sent and journaled, with the last read-back as `world`; the
    /// reason names photo mode when quen's state shows it (finding 26).
    #[test]
    fn a_change_the_world_never_shows_fails() {
        let fx = served("channel-unconfirmed");
        fs::write(
            fx.dir.join("game/bin/x64_dx12/W3QuenState.log"),
            "push flags=129\n",
        )
        .unwrap();
        let server = fake_game(
            &token(&fx),
            1 + CONFIRM_READS,
            Box::new(|r| match &r.verb {
                Verb::WorldGet {} => world(r, "WT_Clear"),
                _ => vec![reply(r.id, true, "weather changing to WT_Mid_Clouds", None)],
            }),
        );
        let mut session = fx.session();
        // Photo mode (flags 129) and quen's pause: both named, and the change said to be possibly pending (finding 31).
        session.live.as_ref().unwrap().paused.set(true);
        let weather = json!({"token": "tok", "name": "WT_Mid_Clouds"});
        let out = run(&mut session, "game_weather", weather);
        assert_eq!(
            (&out["ok"], &out["refused"]),
            (&json!(false), &json!(false)),
            "{out}"
        );
        let why = out["reason"].as_str().unwrap();
        assert!(
            why.contains("WT_Mid_Clouds") && why.contains("photo mode"),
            "{out}"
        );
        assert!(
            why.contains("quen's pause is on")
                && why.contains("may still apply once photo mode closes and quen's pause lifts"),
            "{out}"
        );
        assert_eq!(out["world"]["weather"], "WT_Clear", "{out}");
        assert_eq!(out["reply"], "weather changing to WT_Mid_Clouds", "{out}");
        assert_eq!(server.join().unwrap().len(), 1 + CONFIRM_READS);
        assert_eq!(
            journal(&fx).matches(r#""rec":"done""#).count(),
            1,
            "the change was sent"
        );
    }

    /// A package without world.get (quen-w3 0.1.4 and older refuse the unknown verb): the change is sent, but the result
    /// fails as unverified, never ok.
    #[test]
    fn without_a_read_back_the_change_is_unverified() {
        let fx = served("channel-unverified");
        let server = fake_game(
            &token(&fx),
            2,
            Box::new(|r| match &r.verb {
                Verb::WorldGet {} => {
                    vec![reply(
                        r.id,
                        false,
                        "refused: unknown verb \"world.get\"",
                        None,
                    )]
                }
                _ => vec![reply(r.id, true, "done", None)],
            }),
        );
        let out = fx.run("game_settime", json!({"token": "tok", "day": 1, "hour": 8}));
        assert_eq!(
            (&out["ok"], &out["refused"]),
            (&json!(false), &json!(false)),
            "{out}"
        );
        assert!(
            out["reason"].as_str().unwrap().contains("unverified"),
            "{out}"
        );
        assert!(
            out["game_text"].as_str().unwrap().contains("unknown verb"),
            "{out}"
        );
        assert_eq!(server.join().unwrap().len(), 2);
    }

    /// A load the game refuses as "not exactly one save matches" names the game's saves that match, as listsaves names
    /// them, or says none did (finding 28).
    #[test]
    fn a_refused_load_names_the_matching_saves() {
        let fx = served("channel-load-matches");
        fs::write(fx.dir.join("docs/gamesaves/ManualSave_A.sav"), "").unwrap();
        let lists = std::sync::atomic::AtomicUsize::new(0);
        let server = fake_game(
            &token(&fx),
            4,
            Box::new(move |r| match &r.verb {
                Verb::ListSaves {} => {
                    let saves = match lists.fetch_add(1, Ordering::SeqCst) {
                        0 => json!(["manualsave_a", "ManualSave_A.sav", "quicksave"]),
                        _ => json!([]),
                    };
                    vec![reply(r.id, true, "saves", Some(saves))]
                }
                _ => {
                    let why = "not exactly one save matches ManualSave_A (listsaves lists them)";
                    vec![reply(r.id, false, why, None)]
                }
            }),
        );
        let args = json!({"token": "tok", "save": "ManualSave_A"});
        let two = fx.run("game_load", args.clone());
        assert_eq!(two["refused"], true, "{two}");
        let why = two["reason"].as_str().unwrap();
        assert!(
            why.ends_with("held 3 saves, matching: manualsave_a, ManualSave_A.sav"),
            "{two}"
        );
        assert!(
            two["game_text"].as_str().unwrap().starts_with(NOT_ONE),
            "{two}"
        );
        let none = fx.run("game_load", args);
        let why = none["reason"].as_str().unwrap();
        assert!(why.ends_with("held 0 saves, none matching"), "{none}");
        assert_eq!(server.join().unwrap().len(), 4);
    }

    /// game_load sends the load verb and confirms the load on quen's state: nothing typed, no console to close; then
    /// world_get's read, as `world` (finding 166). A load the game didn't take in time is refused, nothing typed either.
    #[test]
    fn game_load_goes_through_the_channel() {
        let fx = served("channel-load");
        fs::write(fx.dir.join("docs/gamesaves/QuickSave.sav"), "").unwrap();
        let state = fx.dir.join("game/bin/x64_dx12/W3QuenState.log");
        let answered = std::sync::atomic::AtomicUsize::new(0);
        let server = fake_game(
            &token(&fx),
            3,
            Box::new(move |r| {
                if r.verb == (Verb::WorldGet {}) {
                    let world =
                        json!({"player": {"pos": [1, 2, 3], "heading": 0}, "weather": "WT_Clear"});
                    return vec![reply(r.id, true, "ok", Some(world))];
                }
                if answered.fetch_add(1, Ordering::SeqCst) > 0 {
                    return vec![reply(
                        r.id,
                        false,
                        "expired: waited 5100 ms, ttl 5000 ms",
                        None,
                    )];
                }
                // The load: its 0, then gameplay.
                let mut log = fs::OpenOptions::new().append(true).open(&state).unwrap();
                log.write_all(b"push flags=0\npush flags=1\n").unwrap();
                vec![reply(
                    r.id,
                    true,
                    "loading the save matching quicksave",
                    None,
                )]
            }),
        );
        // As the session thread runs the tool.
        let mut session = fx.session();
        let call = session.call(crate::mcp::Conn::nobody(), Value::Null, None);
        let args = json!({"token": "tok", "save": "quicksave.sav"});
        let (done, each) = session.nested(&call, "game_load", &args, false, true);
        let out = session.envelope("game_load", each, done);
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["via"], "channel", "{out}");
        assert_eq!(out["reply"], "loading the save matching quicksave", "{out}");
        assert_eq!(out["flags_after"], json!(["valid"]), "{out}");
        assert_eq!(out["world"]["weather"], "WT_Clear", "{out}");
        assert!(out["timing_s"]["world"].is_number(), "{out}");
        drop(session);
        let late = fx.run("game_load", json!({"token": "tok", "save": "QuickSave"}));
        assert_eq!(late["refused"], true, "{late}");
        assert!(
            late["game_text"].as_str().unwrap().starts_with("expired"),
            "{late}"
        );
        let verbs: Vec<Verb> = server.join().unwrap().into_iter().map(|r| r.verb).collect();
        let load = Verb::Load {
            save: "quicksave".into(),
        };
        assert_eq!(verbs[..2], [load, Verb::WorldGet {}]);
        assert!(fx.calls().is_empty(), "typed: {:?}", fx.calls());
    }

    #[test]
    fn the_tools_refuse_before_sending() {
        let fx = served("channel-refuse");
        let server = fake_game(
            &token(&fx),
            1,
            Box::new(|r| vec![reply(r.id, true, "ok", None)]),
        );
        for (tool, args) in [
            ("game_pause", json!({"token": "nope", "on": true})),
            ("game_pause", json!({"token": "tok"})),
            (
                "game_pause",
                json!({"token": "tok", "on": true, "extra": 1}),
            ),
            (
                "game_settime",
                json!({"token": "tok", "day": 1, "hour": 24}),
            ),
            (
                "game_settime",
                json!({"token": "tok", "day": -1, "hour": 2}),
            ),
            ("game_weather", json!({"token": "tok", "name": ""})),
            ("game_teleport", json!({"token": "tok", "pos": [1, 2]})),
            (
                "game_teleport",
                json!({"token": "tok", "pos": [1e39, 0, 0]}),
            ),
            (
                "game_teleport",
                json!({"token": "tok", "pos": [0, 0, 0], "rot": "north"}),
            ),
            (
                "game_teleport",
                json!({"token": "tok", "pos": [0, 0, 0], "settle_s": 121}),
            ),
        ] {
            let out = fx.run(tool, args.clone());
            assert_eq!(out["refused"], true, "{tool} {args}: {out}");
        }
        // The 0.1.15 live check: hour alone was refused as if day were out of range.
        let out = fx.run("game_settime", json!({"token": "tok", "hour": 9}));
        assert!(
            out["reason"]
                .as_str()
                .unwrap()
                .starts_with("day is required"),
            "{out}"
        );
        // No game loaded: the state-changing verbs wait for one; listsaves goes anyway.
        fs::write(
            fx.dir.join("game/bin/x64_dx12/W3QuenState.log"),
            "push flags=0\n",
        )
        .unwrap();
        let menu = fx.run("game_pause", json!({"token": "tok", "on": true}));
        let why = menu["reason"].as_str().unwrap();
        assert!(why.contains("needs a loaded game"), "{menu}");
        let saves = fx.run("game_listsaves", json!({"token": "tok"}));
        assert_eq!(saves["ok"], true, "{saves}");
        assert_eq!(server.join().unwrap().len(), 1, "only listsaves was sent");
        assert!(journal(&fx).is_empty(), "{}", journal(&fx));
        // Without the package: refused with needs.
        for part in PARTS {
            fs::remove_file(fx.dir.join("game").join(part)).unwrap(); // this test's own synthetic files
        }
        let none = fx.run("game_listsaves", json!({"token": "tok"}));
        assert_eq!(
            none["needs"][0]["dependency"],
            doctor::PACKAGE.name,
            "{none}"
        );
    }
}
