//! `measure_image` (the runner design's phase 3, finding 39): numbers from a screenshot quen took, over a crop, as
//! measurement rows with its `capture_id`, family `screenshot`. quen-core's image module decodes and measures; here the
//! captures rows are found, each file checked against its sha256, and the rows written in one transaction. It reads
//! the files only, and runs on the session thread, so never inside another call's window.

use std::fs;
use std::time::Duration;

use quen_core::hdr::Encoding;
use quen_core::image::{Image, Row};
use quen_core::journal::sha256_hex;
use quen_core::ledger::{Ledger, Measurement, Tag};
use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::game::Fields;
use crate::session::{self, Call, Done, Session};

const METRICS: [&str; 4] = ["channels", "luminance", "hue_share", "diff"];
/// At most this many captures, named crops, and table rows (captures by crops) in one call.
const CAPTURES_MAX: usize = 32;
const CROPS_MAX: usize = 16;
const TABLE_MAX: usize = 64;
const KEYS: [&str; 17] = [
    "token",
    "capture",
    "captures",
    "metrics",
    "crop",
    "crops",
    "crop_unit",
    "hue",
    "s_min",
    "v_min",
    "reference",
    "noise_ref",
    "name",
    "state_label",
    "run_id",
    "note",
    "brief",
];

pub fn tool() -> Value {
    let capture = |what: &str| {
        json!({"type": "string", "description": format!("{what}: its captures id, or its path as captures.path has \
            it (<session>/<tag>.png)")})
    };
    let unit = json!({"type": "number", "minimum": 0, "maximum": 1, "description": "a fraction"});
    json!({
        "name": "measure_image",
        "description": "Numbers from screenshots quen took (game_screenshot, game_frame, sweep_play) over crops, \
            as measurement rows: method_family screenshot, tag M, capture_id and boot (quen_guide: measure_image). \
            metrics: channels (per R, G, B the mean and median of the file's values, srgb8 0-255, pq 0-1 or scrgb, \
            and the mean of linear light), luminance (BT.709 Y of linear light: mean, median, p95, max; nits from \
            HDR files, relative from srgb8: sRGB white = 1), hue_share (share of pixels in an HSV hue range), diff \
            (against reference, noise_ref the floor). captures (up to 32), named crops (up to 16), 64 rows at most: \
            table, a row per capture and crop (brief: numbers only). Reads files only, each checked against its \
            sha256, on the session thread: never during a window. Refused, nothing written (any capture): not quen's screenshot or not an \
            image (an .rdc, a CSV, Nsight's final.png), the file removed or changed, an argument a \
            metric doesn't take, a crop off the frame, a reference of another method, encoding, size or display \
            state.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "token": {"type": "string", "description": "optional: the live session's token (run_plan passes it)"},
                "capture": capture("the screenshot; or captures"),
                "captures": {"type": "array", "minItems": 1, "maxItems": CAPTURES_MAX, "items": capture("a screenshot"), "description": "instead of capture: several, each measured as capture; every row checked before a file is read. The result: captures (each as capture) and table"},
                "metrics": {"type": "array", "minItems": 1, "items": {"type": "string", "enum": METRICS, "description": "a metric"}, "description": "which numbers"},
                "crop": {"type": "array", "minItems": 4, "maxItems": 4, "items": {"type": "number", "description": "x, y, width or height"}, "description": "[x, y, width, height] from the top-left; default the whole frame"},
                "crops": {"type": "array", "minItems": 1, "maxItems": CROPS_MAX, "description": "instead of crop: named crops, names unique. The result's table: a row per capture and crop {capture (id), crop (its name), region (as crop in the result), values, non_finite}", "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "pattern": "^[a-z][a-z0-9_]{0,39}$", "description": "prefixes its rows' metrics, after name (geralt_hair_r_lin_mean)"},
                        "crop": {"type": "array", "minItems": 4, "maxItems": 4, "items": {"type": "number", "description": "x, y, width or height"}, "description": "as crop, in crop_unit"},
                    },
                    "required": ["name", "crop"],
                    "additionalProperties": false,
                }},
                "crop_unit": {"type": "string", "enum": ["px", "fraction"], "description": "px (default): whole pixels. fraction: of the frame's width and height, each edge rounded to a pixel"},
                "hue": {"type": "array", "minItems": 2, "maxItems": 2, "items": {"type": "integer", "minimum": 0, "maximum": 360, "description": "degrees"}, "description": "hue_share: [from, to] degrees, both included; from above to wraps through 0"},
                "s_min": unit.clone(),
                "v_min": unit,
                "reference": capture("diff: the capture to compare with"),
                "noise_ref": capture("diff: a second capture of the screenshot's own state, the noise floor"),
                "name": {"type": "string", "pattern": "^[a-z][a-z0-9_]{0,39}$", "description": "prefixes each metric's name (geralt: geralt_r_lin_mean)"},
                "state_label": {"type": "string", "description": "the rows' A/B label"},
                "run_id": {"type": "string", "description": "the rows' run id"},
                "note": {"type": "string", "description": "added to the rows' note"},
                "brief": {"type": "boolean", "description": "true: the table only, a row of numbers per capture and crop in columns' order; regions, units, paths in the rows"},
            },
            "required": ["metrics"],
            "additionalProperties": false,
        },
    })
}

/// A metric name prefix (measure_image's name, measure_boxes' box names): 1-40 of a-z, 0-9 and _, from a letter.
pub(crate) fn name_ok(n: &str) -> bool {
    n.len() <= 40
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A screenshot's captures row, checked.
struct Shot {
    id: i64,
    path: String,
    sha256: String,
    method: String,
    encoding: Encoding,
    boot: Option<i64>,
    display: Value,
}

/// The screenshot `v` (an id, as a number or text, or a path) names, for argument `key`: one of quen's own
/// (capture.rs's methods), an image encoding, not removed. Reads no file ([`Shot::image`] does).
fn shot(ledger: &Ledger, key: &str, v: &Value) -> Result<Shot, String> {
    let by_id = v
        .as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()));
    let (column, param) = match (by_id, v.as_str()) {
        (Some(id), _) => ("id = ?1", json!(id)),
        (None, Some(path)) if !path.is_empty() => {
            ("path = ?1 COLLATE NOCASE", json!(path.replace('\\', "/")))
        }
        _ => return Err(format!("{key} is a captures id or path")),
    };
    let sql = format!(
        "SELECT id, path, sha256, method, encoding, boot_id, removed_at, display_state FROM captures WHERE {column}"
    );
    let found = ledger.query(&sql, &[param], Duration::from_secs(5));
    let rows = found.map_err(session::ledger_error)?.rows;
    let [row] = &rows[..] else {
        return Err(format!("{key}: no capture {v}"));
    };
    let id = row[0].as_i64().unwrap_or_default();
    let text = |i: usize| row[i].as_str().unwrap_or_default().to_string();
    let (path, method) = (text(1), text(3));
    if method == "ngfx_extract" && path.ends_with("/final.png") {
        return Err(format!(
            "{key}: capture {id} ({path}) is Nsight's final image (ngfx_extract's screenshot op): Nsight makes it from \
             the presented back buffer by a conversion it doesn't name (boot 259's: an 8-bit RGBA PNG with no \
             colour-space chunk, from a 10-bit back buffer on an HDR display), so its encoding is unknown and \
             measure_image doesn't read it"
        ));
    }
    if !crate::capture::IMAGE_METHODS.contains(&method.as_str()) {
        return Err(format!(
            "{key}: capture {id} ({path}) was taken by {method:?}, not by quen's screenshot (methods {}): its numbers \
             aren't family screenshot",
            crate::capture::IMAGE_METHODS.join(", ")
        ));
    }
    let encoding: Encoding = serde_json::from_value(row[4].clone()).map_err(|_| {
        format!(
            "{key}: capture {id} ({path}) has encoding {}: measure_image reads srgb8, pq_bt2020_u16 and scrgb_f16",
            row[4]
        )
    })?;
    if !row[6].is_null() {
        return Err(format!(
            "{key}: capture {id} ({path}) was removed at {}",
            row[6]
        ));
    }
    Ok(Shot {
        id,
        path,
        sha256: text(2),
        method,
        encoding,
        boot: row[5].as_i64(),
        display: row[7].clone(),
    })
}

impl Shot {
    /// Its file, read, checked against its row's sha256 and decoded (argument `key`).
    fn image(&self, config: &Config, key: &str) -> Result<Image, String> {
        let (id, path, encoding) = (self.id, &self.path, self.encoding);
        let file = config.capture_root().join(path);
        let bytes = fs::read(&file).map_err(|e| format!("{key}: {}: {e}", file.display()))?;
        if sha256_hex(&bytes) != self.sha256 {
            return Err(format!(
                "{key}: {}: changed since quen wrote it (sha256)",
                file.display()
            ));
        }
        Image::decode(&bytes, encoding)
            .map_err(|why| format!("{key}: capture {id} ({path}), {encoding}: {why}"))
    }

    /// The result's capture entry, with its image's size.
    fn about(&self, image: &Image) -> Value {
        json!({"id": self.id, "path": self.path, "method": self.method, "encoding": self.encoding,
               "size": [image.width(), image.height()]})
    }
}

pub(crate) fn call(session: &Session, call: &mut Call, args: &Value) -> Result<Fields, Done> {
    let map = args
        .as_object()
        .ok_or("arguments must be an object".to_string())?;
    if let Some(key) = map.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(format!("unknown argument {key:?}").into());
    }
    if let Some(token) = args.get("token") {
        let live = session
            .live
            .as_ref()
            .ok_or("a token, but this quen has no live session".to_string())?;
        if token.as_str() != Some(live.token.as_str()) {
            return Err(
                "wrong token: only the agent that launched the session passes one"
                    .to_string()
                    .into(),
            );
        }
    }
    let metrics: Vec<&str> = args["metrics"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| m.as_str().filter(|m| METRICS.contains(m)))
        .collect::<Option<_>>()
        .filter(|m: &Vec<&str>| !m.is_empty())
        .ok_or(format!("metrics is a list of {}", METRICS.join(", ")))?;
    if (1..metrics.len()).any(|i| metrics[..i].contains(&metrics[i])) {
        return Err("metrics names a metric twice".to_string().into());
    }
    let wants = |m: &str| metrics.contains(&m);
    for (key, metric) in [
        ("hue", "hue_share"),
        ("s_min", "hue_share"),
        ("v_min", "hue_share"),
        ("reference", "diff"),
        ("noise_ref", "diff"),
    ] {
        if map.contains_key(key) && !wants(metric) {
            return Err(format!("{key} is for {metric}, which metrics doesn't list").into());
        }
    }
    let hue = match (wants("hue_share"), args["hue"].as_array()) {
        (false, _) => None,
        (true, Some(h)) => match h
            .iter()
            .map(|d| d.as_u64().filter(|d| *d <= 360))
            .collect::<Option<Vec<_>>>()
        {
            Some(d) if d.len() == 2 => Some([d[0] as u32, d[1] as u32]),
            _ => {
                return Err("hue is [from, to], whole degrees from 0 to 360"
                    .to_string()
                    .into());
            }
        },
        (true, None) => return Err("hue_share needs hue: [from, to] degrees".to_string().into()),
    };
    let fraction_of = |key: &str| match args.get(key) {
        None => Ok(0.0),
        Some(v) => v
            .as_f64()
            .filter(|f| (0.0..=1.0).contains(f))
            .ok_or(format!("{key} is a number from 0 to 1")),
    };
    let (s_min, v_min) = (fraction_of("s_min")?, fraction_of("v_min")?);
    if wants("diff") && !map.contains_key("reference") {
        return Err("diff needs reference: the capture to compare with"
            .to_string()
            .into());
    }
    let four = |v: &Value, what: &str| {
        v.as_array()
            .filter(|a| a.len() == 4)
            .and_then(|a| a.iter().map(Value::as_f64).collect::<Option<Vec<_>>>())
            .map(|c| [c[0], c[1], c[2], c[3]])
            .ok_or(format!("{what} is [x, y, width, height]"))
    };
    // The captures (capture's one, or captures') and the crops (crop's one, None: the whole frame; or crops' named
    // ones). With captures or crops the result is a table, a row per capture and crop (boot 370's ask).
    let captures: Vec<(String, &Value)> = match (args.get("capture"), args.get("captures")) {
        (Some(v), None) => vec![("capture".into(), v)],
        (None, Some(v)) => v
            .as_array()
            .filter(|a| (1..=CAPTURES_MAX).contains(&a.len()))
            .ok_or(format!(
                "captures is a list of 1 to {CAPTURES_MAX} captures"
            ))?
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("captures[{i}]"), v))
            .collect(),
        (Some(_), Some(_)) => return Err("capture or captures, not both".to_string().into()),
        (None, None) => return Err("capture or captures is required".to_string().into()),
    };
    let crops = match (args.get("crop"), args.get("crops")) {
        (crop, None) => vec![(None, crop.map(|v| four(v, "crop")).transpose()?)],
        (None, Some(v)) => {
            let given = v
                .as_array()
                .filter(|a| (1..=CROPS_MAX).contains(&a.len()))
                .ok_or(format!("crops: 1 to {CROPS_MAX} of {{name, crop}}"))?;
            let mut crops: Vec<(Option<String>, Option<[f64; 4]>)> = Vec::new();
            for c in given {
                let map = c.as_object().ok_or("a crop is {name, crop}".to_string())?;
                if let Some(key) = map.keys().find(|k| *k != "name" && *k != "crop") {
                    return Err(format!("a crop: unknown field {key:?}").into());
                }
                let name = c["name"]
                    .as_str()
                    .filter(|n| name_ok(n))
                    .ok_or("a crop's name: 1-40 of a-z, 0-9 and _, from a letter".to_string())?;
                if crops.iter().any(|(n, _)| n.as_deref() == Some(name)) {
                    return Err(format!("crop name {name:?} twice").into());
                }
                let crop = four(&c["crop"], &format!("crop {name}"))?;
                crops.push((Some(name.to_string()), Some(crop)));
            }
            crops
        }
        (Some(_), Some(_)) => return Err("crop or crops, not both".to_string().into()),
    };
    let brief = crate::game::flag(args, "brief")?;
    let table = brief || map.contains_key("captures") || map.contains_key("crops");
    if captures.len() * crops.len() > TABLE_MAX {
        let why = format!(
            "{} captures by {} crops is over {TABLE_MAX} rows",
            captures.len(),
            crops.len()
        );
        return Err(why.into());
    }
    let fraction = match (args.get("crop_unit").map(Value::as_str), crops[0].1) {
        (None | Some(Some("px")), _) => false,
        (Some(Some("fraction")), Some(_)) => true,
        (Some(Some("fraction")), None) => {
            return Err("crop_unit without crop or crops".to_string().into());
        }
        _ => return Err("crop_unit is px or fraction".to_string().into()),
    };
    let text = |key: &str| match args.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or(format!("{key} must be a string")),
    };
    let (name, label, run, note) = (
        text("name")?,
        text("state_label")?,
        text("run_id")?,
        text("note")?,
    );
    if let Some(n) = name.as_deref().filter(|n| !name_ok(n)) {
        return Err(format!("name {n:?}: 1-40 of a-z, 0-9 and _, from a letter").into());
    }
    let config = session.config()?;
    let mut ledger = session::open_ledger(config)?;
    // Every capture's row is checked before any file is read.
    let shots = captures
        .iter()
        .map(|(key, v)| shot(&ledger, key, v))
        .collect::<Result<Vec<_>, _>>()?;
    let mut refs = Vec::new();
    for key in ["reference", "noise_ref"] {
        let Some(v) = args.get(key) else { continue };
        let other = shot(&ledger, key, v)?;
        if let Some(main) = shots
            .iter()
            .find(|m| (&m.method, &m.display) != (&other.method, &other.display))
        {
            return Err(format!(
                "{key}: capture {} was taken by {} with display state {}, capture {} by {} with {}: compare only \
                 captures of one method, encoding and display state",
                other.id, other.method, other.display, main.id, main.method, main.display
            )
            .into());
        }
        refs.push((key, other));
    }
    // What every row's note says after its capture and crop: the hue range, the references.
    let mut shared: Vec<String> = hue
        .map(|[from, to]| format!("hue {from}-{to} s>={s_min} v>={v_min}"))
        .into_iter()
        .collect();
    let mut compared = Map::new();
    let mut against = Vec::new();
    for (key, other) in &refs {
        shared.push(format!("{key} capture {}", other.id));
        compared.insert(key.to_string(), json!({"id": other.id, "path": other.path}));
        against.push(other.image(config, key)?);
    }
    let (mut rows, mut listed, mut table_rows) = (Vec::new(), Vec::new(), Vec::new());
    // brief: per capture and crop, the capture, the crop and its numbers, by their metric's name before the prefixes.
    let mut numbers: Vec<Vec<(String, Value)>> = Vec::new();
    for ((key, _), main) in captures.iter().zip(&shots) {
        if call.stopped() {
            let why = format!("{} at {key}: nothing written", call.stop_cause());
            return Err(why.into());
        }
        let image = main.image(config, key)?;
        call.lap_sum("decode");
        listed.push(main.about(&image));
        for (crop_name, crop) in &crops {
            let at = |e: String| match (table, crop_name) {
                (false, _) => e,
                (true, Some(n)) => format!("{key} crop {n}: {e}"),
                (true, None) => format!("{key}: {e}"),
            };
            let region = image.region(*crop, fraction).map_err(at)?;
            let mut values: Vec<Row> = Vec::new();
            for metric in &metrics {
                match *metric {
                    "channels" => values.extend(image.channels(region).map_err(at)?),
                    "luminance" => values.extend(image.luminance(region).map_err(at)?),
                    "hue_share" => {
                        let [from, to] = hue.unwrap_or_default();
                        values.push(
                            image
                                .hue_share(region, [from, to], s_min, v_min)
                                .map_err(at)?,
                        );
                    }
                    _ => {
                        let diff = image.diff_rows(&against[0], against.get(1), region);
                        values.extend(diff.map_err(at)?);
                    }
                }
            }
            let non_finite = image.non_finite(region).map_err(at)?;
            let mut about = vec![format!(
                "measure_image {} {}x{} crop {},{} {}x{} px",
                image.encoding(),
                image.width(),
                image.height(),
                region.x,
                region.y,
                region.width,
                region.height
            )];
            about.extend(shared.iter().cloned());
            if non_finite > 0 {
                about.push(format!(
                    "{non_finite} pixels with a NaN or infinity left out"
                ));
            }
            about.extend(note.clone());
            let row_note = about.join("; ");
            if brief {
                let head = [("capture", json!(main.id)), ("crop", json!(crop_name))];
                let head = head.map(|(k, v)| (k.to_string(), v));
                let named = values.iter().map(|r| (r.metric.clone(), json!(r.value)));
                let left = (non_finite > 0).then(|| ("non_finite".to_string(), json!(non_finite)));
                numbers.push(head.into_iter().chain(named).chain(left).collect());
            }
            // name, then the crop's name, prefix each metric.
            for prefix in [crop_name, &name].into_iter().flatten() {
                for r in &mut values {
                    r.metric = format!("{prefix}_{}", r.metric);
                }
            }
            rows.extend(values.iter().map(|r| Measurement {
                boot_id: main.boot,
                capture_id: Some(main.id),
                metric: r.metric.clone(),
                value: Some(r.value),
                unit: Some(r.unit.into()),
                state_label: label.clone(),
                method_family: "screenshot".into(),
                tag: Tag::M,
                run_id: run.clone(),
                note: Some(row_note.clone()),
                extraction_id: None,
                world: None,
            }));
            let region = json!([region.x, region.y, region.width, region.height]);
            let mut entry =
                json!({"capture": main.id, "crop": crop_name, "region": region, "values": values});
            if non_finite > 0 {
                entry["non_finite"] = json!(non_finite);
            }
            table_rows.push(entry);
        }
        call.lap_sum("metrics");
    }
    let ids = ledger
        .atomic(|l| {
            rows.iter()
                .map(|m| l.add_measurement(m))
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(session::ledger_error)?;
    for id in ids {
        call.row("measurements", id);
    }
    call.lap("ledger");
    let mut fields = Map::new();
    // Finding 163: 8 captures by 5 crops of 2 metrics filled an agent's context. A metric a row lacks is null.
    if brief {
        let mut columns: Vec<&str> = Vec::new();
        for (m, _) in numbers.iter().flatten() {
            if !columns.contains(&m.as_str()) {
                columns.push(m);
            }
        }
        let table: Vec<Value> = numbers
            .iter()
            .map(|n| {
                let value = |c: &&str| n.iter().find(|(m, _)| m == c).map(|(_, v)| v.clone());
                json!(
                    columns
                        .iter()
                        .map(|c| value(c).unwrap_or_default())
                        .collect::<Vec<_>>()
                )
            })
            .collect();
        fields.insert("columns".into(), json!(columns));
        fields.insert("table".into(), json!(table));
        fields.extend(compared);
        return Ok(fields);
    }
    if table {
        fields.insert("captures".into(), json!(listed));
        fields.extend(compared);
        fields.insert("table".into(), json!(table_rows));
        return Ok(fields);
    }
    // One capture and one crop: today's fields.
    let mut row = table_rows.remove(0);
    fields.insert("capture".into(), listed.remove(0));
    fields.insert("crop".into(), row["region"].take());
    fields.extend(compared);
    fields.insert("values".into(), row["values"].take());
    if let Some(n) = row.get("non_finite") {
        fields.insert("non_finite".into(), n.clone());
    }
    Ok(fields)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::game::tests::Fake;
    use half::f16;
    use quen_core::hdr::{Frame, Pixels};
    use quen_core::ledger::Capture;

    /// Writes `bytes` as `<capture root>/s1/<name>` with a captures row on boot 1 (the Fake's): its id.
    pub(crate) fn stored(
        fx: &Fake,
        name: &str,
        bytes: &[u8],
        method: &str,
        encoding: Option<Encoding>,
    ) -> i64 {
        let dir = fx.dir.join("data/captures/s1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(name), bytes).unwrap();
        let mut ledger = Ledger::open(fx.dir.join("data/state/quen.db")).unwrap();
        let row = Capture {
            boot_id: Some(1),
            path: format!("s1/{name}"),
            sha256: sha256_hex(bytes),
            bytes: bytes.len() as i64,
            kind: name.rsplit('.').next().unwrap().into(),
            method: Some(method.into()),
            encoding,
            display_state: json!({"color_mode": "hdr"}).as_object().cloned(),
            t: "2026-10-17T13:16:00Z".into(),
            ..Capture::default()
        };
        ledger.add_capture(&row).unwrap()
    }

    /// An 8-bit RGB PNG of `px`, as capture.rs encodes the SDR grab.
    pub(crate) fn srgb8(width: u32, height: u32, px: &[[u8; 3]]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&px.concat()).unwrap();
        writer.finish().unwrap();
        out
    }

    fn db(fx: &Fake, sql: &str) -> Vec<Vec<Value>> {
        let l = Ledger::open_readonly(fx.dir.join("data/state/quen.db")).unwrap();
        l.query(sql, &[], Duration::from_secs(5)).unwrap().rows
    }

    /// The design's accept: hand-computed values from each encoding quen's screenshots use, written as rows with the
    /// capture's id and boot, family screenshot; ids and paths both name a capture.
    #[test]
    fn rows_carry_the_capture_id_and_hand_computed_values() {
        let fx = Fake::new("image-rows");
        let px = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [128, 128, 128]];
        let a = stored(
            &fx,
            "A1.png",
            &srgb8(2, 2, &px),
            "printwindow",
            Some(Encoding::Srgb8),
        );
        let mut moved = px;
        moved[3] = [128, 148, 128];
        let b = stored(
            &fx,
            "B1.png",
            &srgb8(2, 2, &moved),
            "printwindow",
            Some(Encoding::Srgb8),
        );
        let mut noisy = px;
        noisy[3] = [130, 128, 128];
        let n = stored(
            &fx,
            "A2.png",
            &srgb8(2, 2, &noisy),
            "printwindow",
            Some(Encoding::Srgb8),
        );
        let out = fx.run(
            "measure_image",
            json!({"token": "tok", "capture": a, "metrics": ["channels", "luminance", "hue_share", "diff"],
                   "hue": [200, 280], "reference": "S1\\b1.PNG", "noise_ref": n.to_string(), "name": "geralt",
                   "state_label": "A", "run_id": "s1-img", "note": "a test"}),
        );
        assert_eq!(out["ok"], true, "{out}");
        let value = |metric: &str| {
            let v = out["values"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["metric"] == metric);
            v.unwrap_or_else(|| panic!("no {metric}: {out}"))["value"]
                .as_f64()
                .unwrap()
        };
        assert_eq!(value("geralt_r_srgb8_mean"), 95.75);
        assert_eq!(value("geralt_r_srgb8_median"), 64.0);
        assert_eq!(value("geralt_hue_200_280_share"), 0.25);
        // 20 levels in one pixel of four against B1, 2 against A2.
        assert_eq!(value("geralt_diff_srgb8_mean"), 5.0);
        assert_eq!(value("geralt_floor_srgb8_mean"), 0.5);
        assert_eq!(value("geralt_diff_over_floor"), 10.0);
        assert_eq!(
            (
                out["reference"]["id"].clone(),
                out["noise_ref"]["id"].clone()
            ),
            (json!(b), json!(n))
        );
        let ids = out["ledger"]["measurements"].as_array().unwrap();
        assert_eq!(ids.len(), 9 + 4 + 1 + 3, "{out}");
        let rows = db(
            &fx,
            "SELECT DISTINCT method_family, tag, capture_id, boot_id, state_label, run_id, note \
                            FROM measurements",
        );
        let note = format!(
            "measure_image srgb8 2x2 crop 0,0 2x2 px; hue 200-280 s>=0 v>=0; reference capture {b}; \
                            noise_ref capture {n}; a test"
        );
        assert_eq!(
            rows,
            [[
                json!("screenshot"),
                json!("M"),
                json!(a),
                json!(1),
                json!("A"),
                json!("s1-img"),
                json!(note)
            ]]
        );

        // HDR: the .npy and the PQ PNG of one shot, 100 and 400 nits gray, give the same luminance in nits.
        let s: Vec<f16> = [100.0f32, 400.0]
            .iter()
            .flat_map(|n| [n / 80.0, n / 80.0, n / 80.0, 1.0])
            .map(f16::from_f32)
            .collect();
        let frame = Frame::new(2, 1, Pixels::ScrgbF16(s)).unwrap();
        let (mut npy, mut png) = (Vec::new(), Vec::new());
        frame.write_npy(&mut npy).unwrap();
        frame.write_png_pq(&mut png).unwrap();
        let ids = [
            stored(&fx, "H1.npy", &npy, "wgc_fp16", Some(Encoding::ScrgbF16)),
            stored(&fx, "H1.png", &png, "wgc_fp16", Some(Encoding::PqBt2020U16)),
        ];
        for id in ids {
            let out = fx.run(
                "measure_image",
                json!({"capture": id, "metrics": ["luminance"], "crop": [0.5, 0, 0.5, 1], "crop_unit": "fraction"}),
            );
            assert_eq!(out["crop"], json!([1, 0, 1, 1]), "{out}");
            let mean = &out["values"][0];
            assert_eq!(mean["metric"], "luminance_nits_mean", "{out}");
            assert!(
                (mean["value"].as_f64().unwrap() - 400.0).abs() < 0.2,
                "{out}"
            );
        }
    }

    /// Refused before anything is written: not quen's screenshot, not an image, gone or changed, arguments a metric
    /// doesn't take, a crop off the frame, a reference of another display state, a wrong token.
    #[test]
    fn refuses_and_writes_nothing() {
        let fx = Fake::new("image-refuse");
        let png = srgb8(2, 1, &[[1, 2, 3], [4, 5, 6]]);
        let shot = stored(&fx, "A1.png", &png, "printwindow", Some(Encoding::Srgb8));
        let rdc = stored(&fx, "R1.rdc", b"synthetic", "renderdoc", None);
        let csv = stored(&fx, "t-trace.csv", b"t_s\n", "actor_trace", None);
        let exr = stored(
            &fx,
            "D1.exr",
            b"synthetic",
            "renodx_devkit",
            Some(Encoding::PqCodesF16),
        );
        let old = stored(&fx, "O1.png", &png, "printwindow", None);
        let nsight = stored(&fx, "final.png", &png, "ngfx_extract", None);
        let changed = stored(&fx, "C1.png", &png, "printwindow", Some(Encoding::Srgb8));
        fs::write(
            fx.dir.join("data/captures/s1/C1.png"),
            srgb8(2, 1, &[[9, 9, 9], [4, 5, 6]]),
        )
        .unwrap();
        let gone = stored(&fx, "G1.png", &png, "printwindow", Some(Encoding::Srgb8));
        Ledger::open(fx.dir.join("data/state/quen.db"))
            .unwrap()
            .mark_removed(gone, "2026-10-17T13:17:00Z", "recycle_bin")
            .unwrap();
        let other = stored(&fx, "B1.png", &png, "printwindow", Some(Encoding::Srgb8));
        let ch = json!(["channels"]);
        for (args, why) in [
            (json!({"capture": rdc, "metrics": ch}), "\"renderdoc\""),
            (json!({"capture": csv, "metrics": ch}), "\"actor_trace\""),
            (json!({"capture": exr, "metrics": ch}), "\"renodx_devkit\""),
            (json!({"capture": old, "metrics": ch}), "encoding null"),
            (
                json!({"capture": nsight, "metrics": ch}),
                "is Nsight's final image (ngfx_extract's screenshot op)",
            ),
            (
                json!({"capture": changed, "metrics": ch}),
                "changed since quen wrote it",
            ),
            (json!({"capture": gone, "metrics": ch}), "was removed"),
            (json!({"capture": 999, "metrics": ch}), "no capture 999"),
            (
                json!({"capture": "s1/none.png", "metrics": ch}),
                "no capture",
            ),
            (
                json!({"capture": shot, "metrics": ["channels", "hue_share"]}),
                "needs hue",
            ),
            (
                json!({"capture": shot, "metrics": ch, "hue": [1, 2]}),
                "hue is for hue_share",
            ),
            (
                json!({"capture": shot, "metrics": ["hue_share"], "hue": [1, 400]}),
                "whole degrees",
            ),
            (
                json!({"capture": shot, "metrics": ["diff"]}),
                "diff needs reference",
            ),
            (
                json!({"capture": shot, "metrics": ch, "noise_ref": other}),
                "noise_ref is for diff",
            ),
            (
                json!({"capture": shot, "metrics": ["sharpness"]}),
                "metrics is a list",
            ),
            (
                json!({"capture": shot, "metrics": ["luminance", "luminance"]}),
                "twice",
            ),
            (
                json!({"capture": shot, "metrics": ch, "crop": [0, 0, 3, 1]}),
                "leaves the 2x1 frame",
            ),
            (
                json!({"capture": shot, "metrics": ch, "crop_unit": "fraction"}),
                "crop_unit without crop",
            ),
            (
                json!({"capture": shot, "metrics": ch, "name": "Geralt"}),
                "name",
            ),
            (
                json!({"capture": shot, "metrics": ch, "token": "nope"}),
                "wrong token",
            ),
            (
                json!({"capture": shot, "metrics": ch, "other": 1}),
                "unknown argument",
            ),
            (
                json!({"capture": shot, "metrics": ["luminance", "diff"], "reference": rdc}),
                "\"renderdoc\"",
            ),
        ] {
            let out = fx.run("measure_image", args.clone());
            let reason = out["reason"].as_str().unwrap_or_default();
            assert!(
                out["refused"] == true && reason.contains(why),
                "{args}: {out}"
            );
        }
        // Another method (or display state): compare only captures of one method, encoding and display state.
        let wgc = stored(&fx, "W1.png", &png, "wgc_fp16", Some(Encoding::Srgb8));
        let out = fx.run(
            "measure_image",
            json!({"capture": shot, "metrics": ["diff"], "reference": wgc}),
        );
        assert!(
            out["reason"]
                .as_str()
                .unwrap()
                .contains("compare only captures of one method"),
            "{out}"
        );
        assert_eq!(db(&fx, "SELECT count(*) FROM measurements"), [[json!(0)]]);
    }

    /// Boot 370's ask (19 calls for four boxes on six stills): captures and named crops in one call, answered as a table
    /// whose rows hold what one call per capture and crop gives, the ledger's metrics named <name>_<crop>_<metric>. Every
    /// capture's row is checked before a file is read, and any refusal writes nothing.
    #[test]
    fn captures_and_named_crops_answer_as_a_table() {
        let fx = Fake::new("image-table");
        let px = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [128, 128, 128]];
        let png = |px: &[[u8; 3]]| srgb8(2, 2, px);
        let a = stored(
            &fx,
            "A1.png",
            &png(&px),
            "printwindow",
            Some(Encoding::Srgb8),
        );
        let b = stored(
            &fx,
            "B1.png",
            &png(&[[10; 3]; 4]),
            "printwindow",
            Some(Encoding::Srgb8),
        );
        let changed = stored(
            &fx,
            "C1.png",
            &png(&px),
            "printwindow",
            Some(Encoding::Srgb8),
        );
        fs::write(fx.dir.join("data/captures/s1/C1.png"), png(&[[0; 3]; 4])).unwrap();
        let crops = json!([{"name": "top", "crop": [0, 0, 2, 1]}, {"name": "corner", "crop": [1, 1, 1, 1]}]);
        let ch = json!(["channels"]);
        let crop = json!([0, 0, 1, 1]);
        for (args, why) in [
            // The changed file comes first, the missing capture last: rows are checked before any file is read.
            (
                json!({"captures": [changed, 999], "metrics": ch}),
                "captures[1]: no capture 999",
            ),
            (
                json!({"captures": [changed], "metrics": ch}),
                "changed since quen wrote it",
            ),
            (
                json!({"capture": a, "captures": [a], "metrics": ch}),
                "capture or captures",
            ),
            (json!({"metrics": ch}), "capture or captures"),
            (json!({"captures": [], "metrics": ch}), "1 to 32"),
            (
                json!({"capture": a, "crop": crop, "crops": crops, "metrics": ch}),
                "crop or crops",
            ),
            (
                json!({"capture": a, "metrics": ch, "crops": [{"name": "x", "crop": crop}, {"name": "x", "crop": crop}]}),
                "crop name \"x\" twice",
            ),
            (
                json!({"capture": a, "metrics": ch, "crops": [{"name": "x", "crop": crop, "box": 1}]}),
                "unknown field",
            ),
            (
                json!({"capture": a, "metrics": ch, "crops": [{"name": "x", "crop": [0, 0, 3, 1]}]}),
                "capture crop x: crop [0, 0, 3, 1] is empty or leaves the 2x2 frame",
            ),
            (
                json!({"captures": vec![a; 32], "metrics": ch, "crops": [crops[0], crops[1], {"name": "x", "crop": crop}]}),
                "over 64 rows",
            ),
        ] {
            let out = fx.run("measure_image", args.clone());
            let reason = out["reason"].as_str().unwrap_or_default();
            assert!(
                out["refused"] == true && reason.contains(why),
                "{args}: {out}"
            );
        }
        assert_eq!(db(&fx, "SELECT count(*) FROM measurements"), [[json!(0)]]);

        let out = fx.run(
            "measure_image",
            json!({"captures": [a, b.to_string()], "metrics": ch, "crops": crops, "name": "g"}),
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["captures"][1]["id"], b, "{out}");
        assert_eq!(out["captures"][0]["size"], json!([2, 2]), "{out}");
        let table = out["table"].as_array().unwrap();
        assert_eq!(
            table
                .iter()
                .map(|r| (r["capture"].clone(), r["crop"].clone()))
                .collect::<Vec<_>>(),
            [(a, "top"), (a, "corner"), (b, "top"), (b, "corner")]
                .map(|(c, n)| (json!(c), json!(n)))
        );
        assert_eq!(table[0]["values"][0]["metric"], "g_top_r_srgb8_mean");
        assert_eq!(table[0]["values"][0]["value"], 127.5);
        assert_eq!(db(&fx, "SELECT count(*) FROM measurements"), [[json!(36)]]);
        // Each row is what one call of its capture and crop gives.
        for row in table {
            let name = row["crop"].as_str().unwrap();
            let crop = &crops
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["name"] == name)
                .unwrap()["crop"];
            let one = fx.run(
                "measure_image",
                json!({"capture": row["capture"], "metrics": ch, "crop": crop, "name": format!("g_{name}")}),
            );
            assert_eq!(
                (&row["values"], &row["region"]),
                (&one["values"], &one["crop"]),
                "{one}"
            );
        }
    }

    /// Finding 163: 8 captures by 5 crops of 2 metrics. brief answers the same numbers, a row per capture and crop in
    /// the columns' order, and none of the regions, units, paths or prefixed names; its envelope is under a third of
    /// the full one's here (sizes printed).
    #[test]
    fn brief_answers_only_the_numbers() {
        let fx = Fake::new("image-brief");
        let captures: Vec<i64> = (0..8u8)
            .map(|i| {
                let px: Vec<[u8; 3]> = (0..64u8)
                    .map(|p| [p * 3 + i, 200 - p, i * 20 + p])
                    .collect();
                let name = format!("B{i}.png");
                stored(
                    &fx,
                    &name,
                    &srgb8(8, 8, &px),
                    "printwindow",
                    Some(Encoding::Srgb8),
                )
            })
            .collect();
        let crops: Vec<Value> = (0..5)
            .map(|c| json!({"name": format!("crop{c}"), "crop": [c, c, 3, 3]}))
            .collect();
        let args = json!({"captures": captures, "metrics": ["channels", "luminance"], "crops": crops, "name": "g"});
        let full = fx.run("measure_image", args.clone());
        let mut brief_args = args;
        brief_args["brief"] = json!(true);
        let brief = fx.run("measure_image", brief_args);
        assert_eq!(
            (&full["ok"], &brief["ok"]),
            (&json!(true), &json!(true)),
            "{brief}"
        );
        let (full_n, brief_n) = (full.to_string().len(), brief.to_string().len());
        eprintln!("measure_image 8x5x2: full {full_n} bytes, brief {brief_n} bytes");
        assert!(brief_n * 3 < full_n, "{full_n} {brief_n}");
        assert!(brief.get("captures").is_none(), "{brief}");
        let columns: Vec<&str> = brief["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap())
            .collect();
        assert_eq!(columns.len(), 2 + 9 + 4, "{columns:?}");
        let (rows, table) = (
            brief["table"].as_array().unwrap(),
            full["table"].as_array().unwrap(),
        );
        assert_eq!(rows.len(), 40);
        for (row, entry) in rows.iter().zip(table) {
            assert_eq!((&row[0], &row[1]), (&entry["capture"], &entry["crop"]));
            let crop = entry["crop"].as_str().unwrap();
            for (c, value) in columns[2..].iter().zip(&row.as_array().unwrap()[2..]) {
                let metric = format!("g_{crop}_{c}");
                let want = entry["values"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["metric"] == metric);
                assert_eq!(Some(value), want.map(|v| &v["value"]), "{metric}");
            }
        }
    }
}
