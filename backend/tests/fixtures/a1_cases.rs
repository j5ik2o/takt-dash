//! One fixed example and 100 deterministic variations per row. Only labels and counts may enter
//! diagnostics.
use serde_json::{json, Value};

pub struct Case {
  pub label:    &'static str,
  pub text:     String,
  pub marks:    Vec<String>,
  pub retained: Vec<&'static str>,
}

// The substitutions are ASCII so they can also be found in encoded protobuf and escaped JSON.
// {v} supplies a variable-length continuation without changing the syntax of the token.
const SHAPES: &[(&str, &str)] = &[
  ("T1", "curl https://u:@{a}@host"),
  ("T2", "curl https://u:@{a}@host;TOKEN={b}@{c}"),
  ("T3", "curl \"https://u:@{a}@host;TOKEN={b}@{c}\""),
  ("T4", "curl https://u:@{a}@host,TOKEN={b}@{c}"),
  ("T5", "https://alice:@{a};token={b}@host"),
  ("userinfo", "https://u:{a}@host"),
  ("inner-at", "https://u:{a}@{b}@host"),
  ("double-at", "https://u:@@host"),
  ("empty-user", "redis://:{a}@host"),
  ("bearer", "Bearer {a}{v}"),
  ("openai", "sk-{a}{v}"),
  ("ghp", "ghp_{a}{v}"),
  ("gho", "gho_{a}{v}"),
  ("github-pat", "github_pat_{a}_{b}{v}"),
  ("slack-bot", "xoxb-{slack_id}-{slack_id}-{a}{v}"),
  ("slack-user", "xoxp-{slack_id}-{slack_id}-{slack_id}-{a}{v}"),
  ("slack-app", "xoxa-{slack_id}-{a}{v}"),
  ("slack-refresh", "xoxr-{slack_id}-{a}{v}"),
  ("slack-session", "xoxs-{slack_id}-{a}{v}"),
  ("aws", "AKIA{a}"),
  ("jwt", "eyJ{a}.eyJ{b}.{c}"),
  ("pem", "-----BEGIN RSA PRIVATE KEY-----\n{a}\n{b}\n-----END RSA PRIVATE KEY-----"),
  ("open-pem", "-----BEGIN PRIVATE KEY-----\n{a}\n{b}"),
  ("password-arg", "--password={a}{v}"),
  ("token-arg", "--token {a}{v}"),
  ("token-env", "FOO_TOKEN={a}{v}"),
  ("secret-export", "export X_SECRET={a}{v}"),
  ("open-arg", "--password=\"{a} {b}\n続き {c}"),
  ("open-env", "export X_SECRET='{a} {b}\n続き {c}"),
  ("overlap", "--token {a} FOO_TOKEN={b}"),
  ("truncation", "{pad}--password={a}{v}{b}"),
  // The '@' that identifies the password is beyond the legacy 512-character cut.
  ("url-truncation", "{pad}https://u:{a}{v}{b}@host"),
];

pub const ROUNDS: usize = 101;
pub const SEED: u64 = 0x805eed;

// SplitMix64. Per-row seeds keep a failure reproducible independently of execution order.
fn next(state: &mut u64) -> u64 {
  *state = state.wrapping_add(0x9e3779b97f4a7c15);
  let x = (*state ^ (*state >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
  let x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
  x ^ (x >> 31)
}

pub fn cases(round: usize) -> Vec<Case> {
  SHAPES
    .iter()
    .enumerate()
    .map(|(i, &(label, template))| {
      let mut state = SEED + ((i as u64) << 16) + round as u64;
      let mut text = template.replace("{slack_id}", "000000000000");
      let mut marks = Vec::new();
      for placeholder in ["{a}", "{b}", "{c}"] {
        if text.contains(placeholder) {
          let mut marker = format!("{:016X}", next(&mut state));
          if round > 0 && label != "aws" && next(&mut state) & 1 == 0 {
            marker.make_ascii_lowercase();
          }
          text = text.replace(placeholder, &marker);
          marks.push(marker);
        }
      }
      let mut retained = Vec::new();
      if template.contains("host") {
        retained.push("host");
      }
      if template.starts_with("curl ") {
        retained.push("curl ");
      }
      if label == "double-at" {
        marks.push("@@host".to_owned());
      }
      let boundary = match label {
        | "T2" | "T3" => Some(";"),
        | "T4" => Some(","),
        | _ => None,
      };
      if let Some(delimiter) = boundary {
        retained.push(delimiter);
      }
      if label == "T3" {
        retained.extend(["\"", "curl \""]);
      }
      let tail = if round == 0 { 20 } else { (next(&mut state) % 96) as usize };
      text = text.replace("{v}", &"z".repeat(if template.contains("{pad}") { 1024 } else { tail }));
      text = text.replace("{pad}", &" ".repeat(470));
      if round > 0 {
        let prefix = ["記録", "line\n", "'quoted'", "😀", "message"][(next(&mut state) % 5) as usize];
        text.insert_str(0, &format!("{prefix}{round} "));
      }
      let case = Case { label, text, marks, retained };
      debug_assert!(case.retained.iter().all(|piece| case.text.contains(piece)), "invalid {label} fixture");
      case
    })
    .collect()
}

// The dynamic property name itself carries a recognizable credential, independent of its value.
pub fn record(case: &Case, round: usize) -> Value {
  let field = format!("Bearer {}", key_mark(round));
  let mut data = json!({(field):"fixture"});
  data[key_mark(round)] = json!("unknown property");
  for key in [
    "Authorization",
    "ToKeN",
    "sECret",
    "Pass_Word",
    "pass-wd",
    "COOKIE",
    "set-CooKie",
    "Api_key",
    "private-Key",
    "creDential",
  ] {
    data[format!("prefix{round}-{key}_field")] = json!([{"value":key_value_mark(round)}]);
  }
  let nested = key_value_mark(round);
  let tool_result = json!({"type":"tool_result","data":{"isError":false,"content":[
    {"x-Api_Key":format!("Bearer {nested}")}, format!("--token {nested}"), format!("FOO_TOKEN={nested}"),
    format!("-----BEGIN PRIVATE KEY-----\n{nested}\n-----END PRIVATE KEY-----")
  ]}});
  json!({"type":"step_complete", "step":case.text, "iteration":1, "persona":"architect", "status":"done",
    "timestamp":"2026-11-13T09:10:00Z", "content":case.text,
    "data":[data,tool_result,
      {"headers":[{"name":"Authorization", "value":key_value_mark(round)}],
       "argv":["--token",key_value_mark(round)]}]})
}

pub fn key_mark(round: usize) -> String {
  format!("FixtureName{:08X}", round)
}
pub fn key_value_mark(round: usize) -> String {
  format!("FixtureValue{:08X}", round)
}
