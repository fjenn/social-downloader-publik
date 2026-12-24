//! Turns subtitle files (json3, vtt, srt, ttml/srv) into plain timed lines.

use super::Segment;
use regex::Regex;
use std::sync::LazyLock;

pub fn parse_subtitles(ext: &str, body: &str) -> Vec<Segment> {
  let body = body.trim_start_matches('\u{feff}');
  let raw = match ext {
    "json3" => parse_json3(body),
    "vtt" | "srt" => parse_cues(body),
    _ if body.trim_start().starts_with('{') => parse_json3(body),
    _ if body.contains("-->") => parse_cues(body),
    _ => parse_xml(body),
  };
  clean(raw)
}

fn parse_json3(body: &str) -> Vec<Segment> {
  let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
    return Vec::new();
  };
  let Some(events) = value.get("events").and_then(|e| e.as_array()) else {
    return Vec::new();
  };
  events
    .iter()
    .filter_map(|event| {
      let start = event.get("tStartMs")?.as_f64()? / 1000.0;
      let text: String = event
        .get("segs")?
        .as_array()?
        .iter()
        .filter_map(|seg| seg.get("utf8")?.as_str())
        .collect();
      Some(Segment { start, text })
    })
    .collect()
}

static TIME_LINE: LazyLock<Regex> = LazyLock::new(|| {
  Regex::new(r"^\s*((?:\d+:)?\d{1,2}:\d{2}[.,]\d{1,3})\s*-->").expect("valid regex")
});

fn parse_cues(body: &str) -> Vec<Segment> {
  let body = body.replace("\r\n", "\n").replace('\r', "\n");
  let mut out: Vec<Segment> = Vec::new();
  let mut in_cue = false;
  for line in body.lines() {
    // A timing line starts a cue even without a blank line before it (TED's
    // empty first cue has none).
    if let Some(caps) = TIME_LINE.captures(line) {
      in_cue = clock_seconds(&caps[1])
        .map(|start| {
          out.push(Segment {
            start,
            text: String::new(),
          })
        })
        .is_some();
    } else if line.is_empty() {
      in_cue = false;
    } else if in_cue {
      if let Some(cue) = out.last_mut() {
        cue.text.push_str(line);
        cue.text.push('\n');
      }
    }
  }
  out
}

static XML_CUE: LazyLock<Regex> = LazyLock::new(|| {
  Regex::new(r#"(?s)<(p|text)\b([^>]*)>(.*?)</(?:p|text)>"#).expect("valid regex")
});
static XML_ATTR: LazyLock<Regex> =
  LazyLock::new(|| Regex::new(r#"\b(begin|start|t)\s*=\s*"([^"]*)""#).expect("valid regex"));
static XML_BREAK: LazyLock<Regex> =
  LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").expect("valid regex"));

fn parse_xml(body: &str) -> Vec<Segment> {
  XML_CUE
    .captures_iter(body)
    .filter_map(|caps| {
      let attr = XML_ATTR.captures(&caps[2])?;
      let value = &attr[2];
      let start = match &attr[1] {
        "t" => value.parse::<f64>().ok()? / 1000.0,
        "start" => value.parse::<f64>().ok()?,
        _ => ttml_time(value)?,
      };
      let text = XML_BREAK.replace_all(&caps[3], "\n").into_owned();
      Some(Segment { start, text })
    })
    .collect()
}

fn ttml_time(value: &str) -> Option<f64> {
  let value = value.trim();
  if let Some(ms) = value.strip_suffix("ms") {
    return ms.parse::<f64>().ok().map(|v| v / 1000.0);
  }
  if let Some(s) = value.strip_suffix('s') {
    return s.parse().ok();
  }
  if let Some(t) = value.strip_suffix('t') {
    // Ticks at the TTML default rate of 10 MHz.
    return t.parse::<f64>().ok().map(|v| v / 10_000_000.0);
  }
  clock_seconds(value)
}

fn clock_seconds(value: &str) -> Option<f64> {
  let value = value.replace(',', ".");
  let mut total = 0.0;
  for part in value.split(':') {
    total = total * 60.0 + part.trim().parse::<f64>().ok()?;
  }
  Some(total)
}

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").expect("valid regex"));
static SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid regex"));

fn decode_entities(text: &str) -> String {
  let mut out = text
    .replace("&nbsp;", " ")
    .replace("&lt;", "<")
    .replace("&gt;", ">")
    .replace("&quot;", "\"")
    .replace("&apos;", "'")
    .replace("&#39;", "'");
  static NUMERIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&#(x?)([0-9a-fA-F]+);").expect("valid regex"));
  out = NUMERIC
    .replace_all(&out, |caps: &regex::Captures| {
      let radix = if caps[1].is_empty() { 10 } else { 16 };
      u32::from_str_radix(&caps[2], radix)
        .ok()
        .and_then(char::from_u32)
        .map(String::from)
        .unwrap_or_default()
    })
    .into_owned();
  out.replace("&amp;", "&")
}

/// Strips markup, drops empty cues and the repeated lines of "rolling"
/// auto-captions (each cue repeats the previous cue's last line).
fn clean(raw: Vec<Segment>) -> Vec<Segment> {
  let mut out: Vec<Segment> = Vec::new();
  let mut recent: Vec<String> = Vec::new();
  for seg in raw {
    // Some srv1 files escape twice ("&amp;#39;").
    let stripped = decode_entities(&decode_entities(&TAG.replace_all(&seg.text, "")));
    let mut fresh = Vec::new();
    for line in stripped.lines() {
      let line = SPACE.replace_all(line, " ").trim().to_string();
      if line.is_empty() || recent.contains(&line) {
        continue;
      }
      recent.push(line.clone());
      if recent.len() > 3 {
        recent.remove(0);
      }
      fresh.push(line);
    }
    if fresh.is_empty() {
      continue;
    }
    out.push(Segment {
      start: seg.start.max(0.0),
      text: fresh.join(" "),
    });
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn texts(segs: &[Segment]) -> Vec<&str> {
    segs.iter().map(|s| s.text.as_str()).collect()
  }

  #[test]
  fn json3_joins_segments_and_skips_newline_events() {
    let body = r#"{"events":[
      {"tStartMs":0,"dDurationMs":1000,"segs":[{"utf8":"Hello"},{"utf8":" world","tOffsetMs":400}]},
      {"tStartMs":1200,"aAppend":1,"segs":[{"utf8":"\n"}]},
      {"tStartMs":2500,"segs":[{"utf8":"Second &amp; last"}]},
      {"tStartMs":3000}
    ]}"#;
    let segs = parse_subtitles("json3", body);
    assert_eq!(texts(&segs), ["Hello world", "Second & last"]);
    assert_eq!(segs[1].start, 2.5);
  }

  #[test]
  fn youtube_rolling_vtt_is_deduplicated() {
    let body = "WEBVTT\nKind: captions\nLanguage: en\n\n\
      00:00:00.160 --> 00:00:02.270 align:start position:0%\n \nso<00:00:00.640><c> today</c>\n\n\
      00:00:02.270 --> 00:00:02.280 align:start position:0%\nso today\n \n\n\
      00:00:02.280 --> 00:00:04.990 align:start position:0%\nso today\nwe<00:00:02.800><c> build</c><c> things</c>\n";
    let segs = parse_subtitles("vtt", body);
    assert_eq!(texts(&segs), ["so today", "we build things"]);
    assert!((segs[1].start - 2.28).abs() < 1e-9);
  }

  #[test]
  fn a_cue_without_a_blank_line_before_it_keeps_its_timing_out_of_the_text() {
    let vtt =
      "WEBVTT\n\n00:00:00.000 --> 00:00:00.001\n \n00:00:00.645 --> 00:00:02.015\nSo in college,\n";
    let segs = parse_subtitles("vtt", vtt);
    assert_eq!(texts(&segs), ["So in college,"]);
    assert_eq!(segs[0].start, 0.645);
  }

  #[test]
  fn srt_with_hours_and_comma_millis() {
    let body = "1\r\n01:02:03,500 --> 01:02:05,000\r\n<i>First</i> line\r\nsecond line\r\n\r\n2\r\n01:02:06,000 --> 01:02:07,000\r\nNext\r\n";
    let segs = parse_subtitles("srt", body);
    assert_eq!(texts(&segs), ["First line second line", "Next"]);
    assert_eq!(segs[0].start, 3723.5);
  }

  #[test]
  fn ttml_and_srv_variants() {
    let ttml = r#"<tt><body><div><p begin="00:00:01.500" end="00:00:02">Hi<br/>there</p><p begin="3s">Bye</p></div></body></tt>"#;
    let segs = parse_subtitles("ttml", ttml);
    assert_eq!(texts(&segs), ["Hi there", "Bye"]);
    assert_eq!(segs[0].start, 1.5);
    assert_eq!(segs[1].start, 3.0);

    let srv1 = r#"<transcript><text start="0.5" dur="1">It&amp;#39;s fine</text></transcript>"#;
    assert_eq!(texts(&parse_subtitles("srv1", srv1)), ["It's fine"]);

    let srv3 = r#"<timedtext><body><p t="1500" d="900">Yes</p></body></timedtext>"#;
    assert_eq!(parse_subtitles("srv3", srv3)[0].start, 1.5);
  }
}
