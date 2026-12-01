//! 公開射影と秘匿情報のマスク。
//!
//! 記録を公開の形へ射影するときに、既知のキーだけを残し、秘匿らしい値と自由文を
//! マスクします。射影の上限（深さ・件数・要約の長さ）はここで一括して持ちます。

use serde_json::Value;

use super::MAX_SUMMARY_CHARS;

const MASK: &str = "***";
/// 公開射影で辿る入れ子の深さの上限（issue #80 A1）。
const MAX_PROJECTION_DEPTH: usize = 8;
/// 公開射影で残す配列の要素数の上限（issue #80 A1）。
const MAX_PROJECTION_ITEMS: usize = 50;
/// 完了したステップの種類。本文（content）を残せるのはこの種類だけです。
const COMPLETION_KINDS: [&str; 2] = ["step_complete", "phase_complete"];
/// エラーの種類。本文や理由を持たず、分類だけを残します。
const ERROR_KINDS: [&str; 3] = ["error", "assistant_error", "tool_result"];
/// 名前（小文字化し `_` と `-` を除いた形）にこれらを含むキーは、値ごと除去します。
const SENSITIVE_KEY_PARTS: [&str; 10] = [
  "authorization",
  "token",
  "secret",
  "password",
  "passwd",
  "cookie",
  "setcookie",
  "apikey",
  "privatekey",
  "credential",
];
/// プロンプト本文のキー（名前を正規化した形）。すべての種類で除去します。
const PROMPT_KEY_NAMES: [&str; 3] = ["systemprompt", "userinstruction", "instruction"];
/// 公開する記録の種類の固定集合（承認設計の分類表）。表に無い種類は、固定の
/// 分類 `unknown` として公開します。元の文字列をそのまま種類にはしません。
const PUBLIC_KINDS: [&str; 30] = [
  "workflow_start",
  "workflow_complete",
  "workflow_abort",
  "workflow_call_start",
  "workflow_call_complete",
  "step_start",
  "step_complete",
  "phase_start",
  "phase_complete",
  "phase_judge_stage",
  "companion_review_round",
  "companion_call",
  "companion_review_skipped",
  "companion_queue_coalesced",
  "interactive_start",
  "interactive_end",
  "init",
  "text",
  "thinking",
  "result",
  "context_compacted",
  "tool_use",
  "tool_result",
  "tool_output",
  "permission_asked",
  "permission_summary",
  "error",
  "assistant_error",
  "rate_limit",
  "usage",
];

/// 元の種類の文字列を、公開する固定の分類へ写します。固定集合に無い種類は
/// `unknown` です。
pub(crate) fn public_kind(raw: &str) -> &str {
  if PUBLIC_KINDS.contains(&raw) {
    raw
  } else {
    "unknown"
  }
}

/// usage の数値として残せる上限。JavaScript の安全整数の最大値です。これを
/// 超える件数は、公開先で正確に表せないため欄ごと省きます。
const SAFE_COUNT_MAX: u64 = 9_007_199_254_740_991;

/// usage の直下の値が、負でない安全整数の件数として公開できるか。
fn is_safe_count(item: &Value) -> bool {
  item.as_u64().is_some_and(|number| number <= SAFE_COUNT_MAX)
    || item.as_i64().is_some_and(|number| number >= 0 && number <= SAFE_COUNT_MAX as i64)
}

/// usage の直下で数値として残せる6つのキー（issue #80 A1 の使用量の例外）。
const USAGE_KEYS: [&str; 6] = [
  "input_tokens",
  "output_tokens",
  "total_tokens",
  "cached_input_tokens",
  "cache_creation_input_tokens",
  "cache_read_input_tokens",
];
/// 公開記録の JSON に残す既知のキー（issue #80 A1）。公開記録は [`project_known_fields`] で
/// このキーだけを残して組み直します。読み取りの射影（[`sanitize`]）は別の契約で、
/// 無害な未知の項目を保ちます。
const KNOWN_KEYS: [&str; 42] = [
  "type",
  "event",
  "event_type",
  "kind",
  "data",
  "timestamp",
  "step",
  "persona",
  "iteration",
  "status",
  "model",
  "provider",
  "stack",
  "parallel",
  "isError",
  "content",
  "usage",
  "success",
  "usage_missing",
  "reason",
  "tool",
  "name",
  "value",
  "headers",
  "argv",
  "phase",
  "phase_name",
  "stage",
  "method",
  "rule",
  "result",
  "text",
  "items",
  "index",
  "id",
  "role",
  "next_step",
  "attempt",
  "exit_code",
  "duration_ms",
  "started_at",
  "ended_at",
];

/// エラーの種類のオブジェクトに残すキー。
const ERROR_OBJECT_KEYS: [&str; 15] = [
  "type",
  "kind",
  "event",
  "event_type",
  "data",
  "timestamp",
  "step",
  "persona",
  "iteration",
  "status",
  "model",
  "workflow",
  "stack",
  "parallel",
  "isError",
];

/// 公開記録の JSON を、既知のキーだけで組み直す（issue #80 A1）。
///
/// 読み取りの射影（[`sanitize`]）は無害な未知の項目を保ちますが、公開する記録の JSON は
/// 型付きの公開構築として、既知のキーだけを残し、型の合わない値はその欄を
/// 省きます。`usage` の直下は6つのキーだけです。文字列の印付けは
/// [`sanitize`] の担当です。
pub(crate) fn project_known_fields(value: &mut Value) {
  project_known_fields_at(value, None);
}

/// 既知の項目の値の型。型の合わない値は、その欄を省きます（承認設計の
/// 「既知のイベントで誤った型の値はその欄を省く」）。ここに無い項目は、値の
/// 形を問いません。
fn known_field_type_ok(key: &str, item: &Value) -> bool {
  match key {
    | "type" | "event_type" | "kind" | "timestamp" | "step" | "persona" | "status" | "model" | "provider" | "tool"
    | "name" | "phase_name" | "stage" | "method" | "rule" | "reason" | "text" | "role" | "next_step" | "workflow"
    | "started_at" | "ended_at" => item.is_string(),
    | "iteration" | "index" | "attempt" | "exit_code" | "duration_ms" | "phase" => item.is_i64() || item.is_u64(),
    | "parallel" | "isError" | "success" | "usage_missing" => item.is_boolean(),
    | "event" | "usage" => item.is_object(),
    | "argv" => item.is_array(),
    | _ => true,
  }
}

fn project_known_fields_at(value: &mut Value, parent_key: Option<&str>) {
  match value {
    | Value::Object(map) => {
      map.retain(|key, item| {
        if parent_key == Some("usage") {
          return USAGE_KEYS.contains(&key.as_str()) && is_safe_count(item);
        }
        // step の名前は未確認の主張のため、公開記録の JSON には残しません
        // （承認設計101行）。
        key != "step" && KNOWN_KEYS.contains(&key.as_str()) && known_field_type_ok(key, item)
      });
      let keys: Vec<String> = map.keys().cloned().collect();
      for key in keys {
        if let Some(item) = map.get_mut(&key) {
          project_known_fields_at(item, Some(key.as_str()));
        }
      }
    },
    | Value::Array(items) => {
      for item in items.iter_mut() {
        project_known_fields_at(item, parent_key);
      }
    },
    | _ => {},
  }
}

/// キーの名前を照合用に正規化する（小文字化し、`_` と `-` を除く）。
fn normalize_key(key: &str) -> String {
  key.chars().filter(|character| *character != '_' && *character != '-').flat_map(char::to_lowercase).collect()
}

/// 正規化した名前が秘密を表す部分を含むか。
fn is_sensitive_name(normalized: &str) -> bool {
  SENSITIVE_KEY_PARTS.iter().any(|part| normalized.contains(part))
}

/// キーが平らな項目名か（空白や引用符を含む動的なキーは公開しません）。
fn is_plain_key(key: &str) -> bool {
  !key.is_empty()
    && key.len() <= 128
    && key.chars().all(|character| character.is_alphanumeric() || matches!(character, '_' | '-' | '.'))
    && !key.chars().next().is_some_and(|first| first.is_ascii_digit())
}

/// 生成された印のように見えるキー（長い桁の並びを含む）は動的なキーとして除去します。
fn looks_generated_key(key: &str) -> bool {
  let mut run = 0_usize;
  for character in key.chars() {
    if character.is_ascii_digit() {
      run += 1;
      if run >= 6 {
        return true;
      }
    } else {
      run = 0;
    }
  }
  false
}

/// 記録の種類。`type`、包んだ出来事の `event.type`/`event.event_type`/`event.kind`、
/// `event_type`、`kind` の順に見ます。包みと入れ子で種類の綴りが違っても、同じ
/// 固定分類へ寄せます（issue #80 A1）。
pub(crate) fn record_kind(record: &Value) -> Option<&str> {
  record
    .get("type")
    .and_then(Value::as_str)
    .or_else(|| record.get("event").and_then(|event| event.get("type")).and_then(Value::as_str))
    .or_else(|| record.get("event").and_then(|event| event.get("event_type")).and_then(Value::as_str))
    .or_else(|| record.get("event").and_then(|event| event.get("kind")).and_then(Value::as_str))
    .or_else(|| record.get("event_type").and_then(Value::as_str))
    .or_else(|| record.get("kind").and_then(Value::as_str))
}

/// 開始の種類か（`task` と本文の別名を落とす対象）。
fn is_start_kind(kind: Option<&str>) -> bool {
  kind.is_some_and(|kind| kind.ends_with("_start"))
}

/// 記録へ公開射影を適用する（issue #80 A1）。
///
/// 入口で読み取った記録を、公開してよい形だけに作り替えます。プロンプト本文と秘密らしい名前の
/// 項目は値ごと除去し、残す文字列は秘密の形を印へ置き換えてから長さの上限で切ります。
/// 完了したステップの本文だけは、射影を通したうえで残します。エラーの種類は分類だけを残し、
/// 認識できない本文は残しません。射影は冪等です（射影済みの記録へ再適用しても変わりません）。
pub(crate) fn sanitize(value: &mut Value) {
  let root_kind = record_kind(value).map(str::to_owned);
  sanitize_value(value, 0, true, root_kind.as_deref(), None);
}

fn sanitize_value(value: &mut Value, depth: usize, root: bool, root_kind: Option<&str>, parent_key: Option<&str>) {
  match value {
    | Value::Object(map) => {
      if depth > MAX_PROJECTION_DEPTH {
        map.clear();
        return;
      }
      // 自分自身の種類は、記録全体の分類（record_kind）と同じ項目で判定します。
      // `kind` だけで種類を示す記録や、包まれた出来事の本体も、ここで同じ
      // エラー分類へ揃えます。
      let own_kind = map
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| map.get("event_type").and_then(Value::as_str))
        .or_else(|| map.get("kind").and_then(Value::as_str))
        .map(str::to_owned);
      let is_error_object = own_kind.as_deref().is_some_and(|kind| ERROR_KINDS.contains(&kind));
      map.retain(|key, item| {
        let normalized = normalize_key(key);
        if PROMPT_KEY_NAMES.contains(&normalized.as_str()) {
          return false;
        }
        if key == "content" && !(root && root_kind.is_some_and(|kind| COMPLETION_KINDS.contains(&kind))) {
          return false;
        }
        if root && is_start_kind(root_kind) && key == "task" {
          return false;
        }
        if is_error_object && !ERROR_OBJECT_KEYS.contains(&key.as_str()) {
          return false;
        }
        if parent_key == Some("usage") {
          // 使用量の例外は、6つのキーの負でない安全整数の数値だけを残します。
          return USAGE_KEYS.contains(&key.as_str()) && is_safe_count(item);
        }
        if is_sensitive_name(&normalized) {
          return false;
        }
        if !is_plain_key(key) || looks_generated_key(key) {
          return false;
        }
        true
      });
      if is_error_object {
        // エラーの data は分類（isError）だけを残します。
        let keep_data = match map.get_mut("data") {
          | Some(Value::Object(data)) => {
            let is_error = data.get("isError").cloned();
            data.clear();
            if let Some(is_error) = is_error {
              if is_error.is_boolean() {
                data.insert("isError".to_owned(), is_error);
              }
            }
            true
          },
          | Some(_) => false,
          | None => true,
        };
        if !keep_data {
          map.remove("data");
        }
      }
      let keys: Vec<String> = map.keys().cloned().collect();
      for key in keys {
        let normalized = normalize_key(&key);
        if let Some(item) = map.get_mut(&key) {
          sanitize_value(item, depth + 1, false, root_kind, Some(&normalized));
        }
      }
      project_pairs(map);
    },
    | Value::Array(items) => {
      if depth > MAX_PROJECTION_DEPTH {
        items.clear();
        return;
      }
      items.truncate(MAX_PROJECTION_ITEMS);
      for item in items.iter_mut() {
        sanitize_value(item, depth + 1, false, root_kind, parent_key);
      }
    },
    | Value::String(text) => {
      *text = mask_text(text);
      // 上限を超えて切った文字列だけ、末尾に省略記号を付けます（issue #230）。
      if text.chars().nth(MAX_SUMMARY_CHARS).is_some() {
        *text = crate::model::truncate_chars(text, MAX_SUMMARY_CHARS);
      }
    },
    | _ => {},
  }
}

/// headers の名前と値の組と、argv の引数と次の要素の組を、親の単位で判定します。
fn project_pairs(map: &mut serde_json::Map<String, Value>) {
  if let Some(Value::String(name)) = map.get("name") {
    if is_sensitive_name(&normalize_key(name)) && map.contains_key("value") {
      map.insert("value".to_owned(), Value::String(MASK.to_owned()));
    }
  }
  if let Some(Value::Array(argv)) = map.get_mut("argv") {
    let mut index = 0;
    while index < argv.len() {
      let flag = argv[index].as_str().and_then(sensitive_flag_name);
      if let Some(name) = flag {
        if name.1 {
          index += 1;
        } else if index + 1 < argv.len() && argv[index + 1].is_string() {
          argv[index + 1] = Value::String(MASK.to_owned());
          index += 2;
        } else {
          index += 1;
        }
      } else {
        index += 1;
      }
    }
  }
}

/// `--名前` か `--名前=値` の形で、名前が秘密を表す引数なら（名前, `=` 付きか）を返す。
fn sensitive_flag_name(argument: &str) -> Option<(&str, bool)> {
  let rest = argument.strip_prefix("--")?;
  let (name, has_value) = match rest.split_once('=') {
    | Some((name, _)) => (name, true),
    | None => (rest, false),
  };
  if !name.is_empty() && is_sensitive_name(&normalize_key(name)) {
    Some((name, has_value))
  } else {
    None
  }
}

/// 判定が曖昧な値全体を差し替える固定の欠落（承認設計103行）。
const OMITTED_TEXT: &str = "（省略）";

/// 印の範囲の件数の上限。範囲の一覧と、整列のための複製が、作業領域の
/// 上限を圧迫しない件数に抑えます（承認設計69・103行）。上限を超える値は
/// 欠落として扱います。
const MAX_MASK_RANGES: usize = 2048;

/// 範囲の収集中の判定状態。曖昧な交差と、範囲の上限超過を記録します。
#[derive(Default)]
struct MaskScan {
  ambiguous: bool,
  exceeded:  bool,
}

impl MaskScan {
  fn failed(&self) -> bool {
    self.ambiguous || self.exceeded
  }
}

/// 印の範囲を1件足す。上限を超える場合は、値全体を欠落にする印を立てます。
fn push_range(ranges: &mut Vec<(usize, usize)>, scan: &mut MaskScan, span: (usize, usize)) {
  if ranges.len() >= MAX_MASK_RANGES {
    scan.exceeded = true;
    return;
  }
  ranges.push(span);
}

/// 後段の引き金を、前の段で印になった範囲との関係で判定する。完全に
/// 内包されていれば引き金は使わない（順次の置換では印に置き換わって
/// 消えているため）。一部だけ交差する場合は、未被覆の部分だけで確定
/// できないため、値全体を曖昧として欠落にします。
fn trigger_usable(ranges: &[(usize, usize)], scan: &mut MaskScan, span: (usize, usize)) -> bool {
  if ranges.iter().any(|&(start, end)| start <= span.0 && span.1 <= end) {
    return false;
  }
  if ranges.iter().any(|&(start, end)| span.0 < end && start < span.1) {
    scan.ambiguous = true;
    return false;
  }
  true
}

/// 文字列の中の秘密の形を印へ置き換える。切り詰めはしません。
///
/// 検出は全て原文の上で行い、範囲を集めて併合してから一度だけ書き換えます。
/// 書き換えた文字列を次の検査へ渡す順次の置換はしません（承認設計103行）。
/// 判定が曖昧な値と、範囲の収集が作業領域の予算に収まらない値は、値全体を
/// 固定の欠落にします。
pub(crate) fn mask_text(text: &str) -> String {
  mask_text_checked(text).unwrap_or_else(|| OMITTED_TEXT.to_owned())
}

fn mask_text_checked(text: &str) -> Option<String> {
  let mut ranges: Vec<(usize, usize)> = Vec::new();
  let mut scan = MaskScan::default();
  pem_ranges(text, &mut ranges, &mut scan);
  jwt_ranges(text, &mut ranges, &mut scan);
  url_userinfo_ranges(text, &mut ranges, &mut scan);
  bearer_ranges(text, &mut ranges, &mut scan);
  known_token_ranges(text, &mut ranges, &mut scan);
  flag_value_ranges(text, &mut ranges, &mut scan);
  env_value_ranges(text, &mut ranges, &mut scan);
  if scan.failed() {
    return None;
  }
  Some(apply_mask_ranges(text, &ranges))
}

/// 集めた範囲を、重なりと隣接を併合してから印へ置き換える。
fn apply_mask_ranges(text: &str, ranges: &[(usize, usize)]) -> String {
  if ranges.is_empty() {
    return text.to_owned();
  }
  let mut sorted: Vec<(usize, usize)> = ranges.to_vec();
  sorted.sort_unstable();
  let mut output = String::with_capacity(text.len());
  let mut copied = 0_usize;
  let mut current: Option<(usize, usize)> = None;
  for (start, end) in sorted {
    match &mut current {
      | Some((_, current_end)) if start <= *current_end => {
        *current_end = (*current_end).max(end);
      },
      | _ => {
        if let Some((span_start, span_end)) = current.take() {
          output.push_str(&text[copied..span_start]);
          output.push_str(MASK);
          copied = span_end;
        }
        current = Some((start, end));
      },
    }
  }
  if let Some((span_start, span_end)) = current {
    output.push_str(&text[copied..span_start]);
    output.push_str(MASK);
    copied = span_end;
  }
  output.push_str(&text[copied..]);
  output
}

/// 名前や短い表示へ使う公開射影（印への置き換えと長さの上限）。
pub(crate) fn public_text(text: &str) -> String {
  let masked = mask_text(text);
  if masked.chars().nth(MAX_SUMMARY_CHARS).is_some() {
    crate::model::truncate_chars(&masked, MAX_SUMMARY_CHARS)
  } else {
    masked
  }
}

/// PEM の秘密鍵ブロックの範囲。終わりの印が無いブロックは末尾までです。
fn pem_ranges(text: &str, ranges: &mut Vec<(usize, usize)>, scan: &mut MaskScan) {
  let mut rest = text;
  let mut base = 0_usize;
  loop {
    let Some(begin) = rest.find("-----BEGIN ") else {
      return;
    };
    let header_end = rest[begin + 11..].find("-----").map(|offset| begin + 11 + offset + 5);
    let is_private = header_end.is_some_and(|end| rest[begin..end].contains("PRIVATE KEY"));
    if !is_private {
      match header_end {
        | Some(upto) => {
          base += upto;
          rest = &rest[upto..];
          continue;
        },
        | None => return,
      }
    }
    let after_header = &rest[header_end.expect("秘密鍵のヘッダには終わりがあります")..];
    let end = match after_header.find("-----END ") {
      | Some(end_begin) => {
        let tail = &after_header[end_begin + 9..];
        match tail.find("-----") {
          | Some(end_offset) => rest.len() - tail.len() + end_offset + 5,
          | None => rest.len(),
        }
      },
      | None => rest.len(),
    };
    push_range(ranges, scan, (base + begin, base + end));
    if scan.failed() {
      return;
    }
    base += end;
    rest = &rest[end..];
    if rest.is_empty() {
      return;
    }
  }
}

/// JWT の形（`eyJ` で始まる3つの区切り）の範囲。
fn jwt_ranges(text: &str, ranges: &mut Vec<(usize, usize)>, scan: &mut MaskScan) {
  let mut rest = text;
  let mut base = 0_usize;
  while let Some(start) = rest.find("eyJ") {
    let candidate = &rest[start..];
    let mut segments = candidate.splitn(4, '.');
    let first = segments.next().unwrap_or_default();
    let second = segments.next();
    let third = segments.next();
    let is_segment = |segment: &str| {
      !segment.is_empty() && segment.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '='))
    };
    let token_len = match (second, third) {
      | (Some(second), Some(third)) if is_segment(first) && is_segment(second) => {
        let third_len = third.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=')).count();
        first.len() + 1 + second.len() + 1 + third_len
      },
      | _ => 0,
    };
    if token_len == 0 {
      base += start + 3;
      rest = &rest[start + 3..];
      continue;
    }
    let span = (base + start, base + start + token_len);
    if trigger_usable(ranges, scan, span) {
      push_range(ranges, scan, span);
    }
    if scan.failed() {
      return;
    }
    base += start + token_len;
    rest = &rest[start + token_len..];
  }
}

/// URL の authority にあるユーザー情報の、伏せる範囲。ホストは残します。
///
/// authority は空白・引用符・`/`・`?`・`#` で終わります。その中では、まず `;` や `,` の
/// 手前までを authority とみなしてホストを探し、見つからなければ区切りの先まで広げて
/// 探し直します（パスワードの中に `;` や `@` を含む形に対応するため）。どちらでも
/// ホストを特定できなければ、最後の `@` の手前をユーザー情報として置き換えます。
fn url_userinfo_ranges(text: &str, ranges: &mut Vec<(usize, usize)>, scan: &mut MaskScan) {
  let mut rest = text;
  let mut base = 0_usize;
  while let Some(scheme_end) = rest.find("://") {
    let authority_start = scheme_end + 3;
    let tail = &rest[authority_start..];
    let authority_len = tail
      .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '/' | '?' | '#'))
      .unwrap_or(tail.len());
    let authority = &tail[..authority_len];
    if trigger_usable(ranges, scan, (base + scheme_end, base + authority_start)) {
      if let Some((start, end)) = authority_userinfo_span(authority) {
        push_range(ranges, scan, (base + authority_start + start, base + authority_start + end));
      }
    }
    if scan.failed() {
      return;
    }
    base += authority_start + authority_len;
    rest = &tail[authority_len..];
  }
}

/// authority の中で伏せる範囲（ユーザー情報の全体、または `:` の後ろ）を返す。
/// `@` が無ければ `None` です。
fn authority_userinfo_span(authority: &str) -> Option<(usize, usize)> {
  if !authority.contains('@') {
    return None;
  }
  let mut boundaries: Vec<usize> =
    authority.char_indices().filter(|(_, c)| matches!(c, ';' | ',')).map(|(index, _)| index).collect();
  boundaries.push(authority.len());
  for boundary in boundaries {
    let part = &authority[..boundary];
    if let Some(at) = valid_host_at(part) {
      return Some(userinfo_span(&part[..at], at));
    }
  }
  let at = authority.rfind('@')?;
  Some(userinfo_span(&authority[..at], at))
}

/// ユーザー情報の中で伏せる範囲。ユーザー名と区切りの `:` は残します。
fn userinfo_span(userinfo: &str, at: usize) -> (usize, usize) {
  match userinfo.find(':') {
    | Some(colon) => (colon + 1, at),
    | None => (0, at),
  }
}

/// authority の中で、妥当なホストが続く最初の `@` の位置を返す。
fn valid_host_at(authority: &str) -> Option<usize> {
  for (at, _) in authority.match_indices('@') {
    let after = &authority[at + 1..];
    let host_len = after.find([';', ',', '/', '?', '#']).unwrap_or(after.len());
    if is_valid_host(&after[..host_len]) {
      return Some(at);
    }
  }
  None
}

/// ホスト名として妥当な形か（印や区切りを含まない）。長い16進文字列は印とみなします。
fn is_valid_host(host: &str) -> bool {
  if host.is_empty() || host.len() > 253 {
    return false;
  }
  let (name, _port) = match host.rsplit_once(':') {
    | Some((name, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => (name, port),
    | _ => (host, ""),
  };
  if name.len() >= 8 && name.chars().all(|c| c.is_ascii_hexdigit()) {
    return false;
  }
  !name.is_empty()
    && !name.starts_with('.')
    && !name.ends_with('.')
    && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// 値の範囲（バイト数）。引用符で始まる値は対応する引用符まで、無ければ空白や区切りまでです。
/// 引用符の内側でバックスラッシュに続く引用符はエスケープとして扱い、値の終わりに
/// しません。閉じていない引用符の値は末尾までです。戻り値は (値の長さ, 引用符で
/// 囲まれていたか) です。
fn value_extent(text: &str) -> (usize, bool) {
  let mut chars = text.char_indices();
  match chars.next() {
    | Some((_, quote)) if quote == '"' || quote == '\'' => {
      let mut escaped = false;
      for (index, character) in chars {
        if escaped {
          escaped = false;
        } else if character == '\\' {
          escaped = true;
        } else if character == quote {
          return (index, true);
        }
      }
      (text.len(), true)
    },
    | _ => {
      let end =
        text.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ';' | ',')).unwrap_or(text.len());
      (end, false)
    },
  }
}

/// 値の範囲のうち、印へ置き換える範囲を返す。引用符で囲まれた値は、引用符を
/// 残して内側だけを伏せます。
fn masked_value_span(value_start: usize, len: usize, quoted: bool) -> (usize, usize) {
  if quoted {
    (value_start + 1, value_start + len)
  } else {
    (value_start, value_start + len)
  }
}

/// `Bearer` の後に続く印の範囲。
fn bearer_ranges(text: &str, ranges: &mut Vec<(usize, usize)>, scan: &mut MaskScan) {
  let bytes = text.as_bytes();
  let mut search = 0_usize;
  while search + 6 <= bytes.len() {
    if !bytes[search..search + 6].eq_ignore_ascii_case(b"bearer") {
      search += 1;
      continue;
    }
    let before_ok = search == 0 || !bytes[search - 1].is_ascii_alphanumeric();
    let after = search + 6;
    let mut token_start = after;
    while token_start < text.len() && text.as_bytes()[token_start].is_ascii_whitespace() {
      token_start += 1;
    }
    if !before_ok || token_start == after || token_start >= text.len() {
      search = after;
      continue;
    }
    let (token_len, _) = value_extent(&text[token_start..]);
    if token_len == 0 {
      search = after;
      continue;
    }
    if trigger_usable(ranges, scan, (search, after)) {
      push_range(ranges, scan, (token_start, token_start + token_len));
    }
    if scan.failed() {
      return;
    }
    search = token_start + token_len;
  }
}

/// 既知の接頭辞を持つ印（API キーやアクセストークンの形）の範囲。
fn known_token_ranges(text: &str, ranges: &mut Vec<(usize, usize)>, scan: &mut MaskScan) {
  const PREFIXES: [&str; 10] =
    ["github_pat_", "ghp_", "gho_", "xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-", "sk-", "AKIA"];
  let mut rest = text;
  let mut base = 0_usize;
  loop {
    let mut earliest: Option<(usize, &str)> = None;
    for prefix in PREFIXES {
      let mut from = 0_usize;
      while let Some(found) = rest[from..].find(prefix) {
        let index = from + found;
        // 単語の途中にある接頭辞（task- の中の sk- など）は印とみなしません。
        let boundary_ok =
          index == 0 || !rest.as_bytes()[index - 1].is_ascii_alphanumeric() && rest.as_bytes()[index - 1] != b'_';
        if boundary_ok {
          if earliest.is_none_or(|(current, _)| index < current) {
            earliest = Some((index, prefix));
          }
          break;
        }
        from = index + 1;
      }
    }
    let Some((index, prefix)) = earliest else {
      return;
    };
    let token_start = index + prefix.len();
    let token_len = rest[token_start..]
      .chars()
      .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+'))
      .map(char::len_utf8)
      .sum::<usize>();
    if token_len == 0 {
      base += token_start;
      rest = &rest[token_start..];
      continue;
    }
    if trigger_usable(ranges, scan, (base + index, base + token_start)) {
      push_range(ranges, scan, (base + index, base + token_start + token_len));
    }
    if scan.failed() {
      return;
    }
    base += token_start + token_len;
    rest = &rest[token_start + token_len..];
  }
}

/// `--名前=値` と `--名前 値` の値（名前が秘密を表すもの）の範囲。
fn flag_value_ranges(text: &str, ranges: &mut Vec<(usize, usize)>, scan: &mut MaskScan) {
  let mut rest = text;
  let mut base = 0_usize;
  while let Some(index) = rest.find("--") {
    let after = &rest[index + 2..];
    let name_len = after
      .chars()
      .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
      .map(char::len_utf8)
      .sum::<usize>();
    let name = &after[..name_len];
    if name.is_empty() || !is_sensitive_name(&normalize_key(name)) {
      base += index + 2;
      rest = after;
      continue;
    }
    let value_at = index + 2 + name_len;
    let tail = &rest[value_at..];
    if let Some(stripped) = tail.strip_prefix('=') {
      let (len, quoted) = value_extent(stripped);
      let value_start = base + value_at + 1;
      if trigger_usable(ranges, scan, (base + index, value_start)) {
        push_range(ranges, scan, masked_value_span(value_start, len, quoted));
      }
      if scan.failed() {
        return;
      }
      base += value_at + 1 + len;
      rest = &stripped[len..];
      continue;
    }
    let skipped = tail.len() - tail.trim_start().len();
    if skipped == 0 || tail.trim_start().is_empty() {
      base += value_at;
      rest = tail;
      continue;
    }
    let value = &tail[skipped..];
    let (len, quoted) = value_extent(value);
    let value_start = base + value_at + skipped;
    if trigger_usable(ranges, scan, (base + index, value_start)) {
      push_range(ranges, scan, masked_value_span(value_start, len, quoted));
    }
    if scan.failed() {
      return;
    }
    base += value_at + skipped + len;
    rest = &value[len..];
    if rest.is_empty() {
      break;
    }
  }
}

/// `名前=値` の値（名前が秘密を表すもの）の範囲。
fn env_value_ranges(text: &str, ranges: &mut Vec<(usize, usize)>, scan: &mut MaskScan) {
  let bytes = text.as_bytes();
  let mut search = 0_usize;
  while search < bytes.len() {
    let first = bytes[search];
    if !(first.is_ascii_alphabetic() || first == b'_') {
      search += 1;
      continue;
    }
    let mut end = search + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
      end += 1;
    }
    let name = &text[search..end];
    let boundary_ok = search == 0 || !(bytes[search - 1].is_ascii_alphanumeric() || bytes[search - 1] == b'_');
    if !boundary_ok || end >= bytes.len() || bytes[end] != b'=' || !is_sensitive_name(&normalize_key(name)) {
      search = end;
      continue;
    }
    let value_start = end + 1;
    let (len, quoted) = value_extent(&text[value_start..]);
    if trigger_usable(ranges, scan, (search, value_start)) {
      push_range(ranges, scan, masked_value_span(value_start, len, quoted));
    }
    if scan.failed() {
      return;
    }
    search = value_start + len;
    if quoted && len >= text[value_start..].len() {
      break;
    }
  }
}

/// 道具名の公開形。秘密の形を含む名前と、識別子の形でない自由文の名前は固定の名前にします。
/// どちらの疑いも無い名前は、従来どおり要約の上限で切り詰めて残します。
pub(crate) fn public_tool_name(name: &str) -> String {
  const KNOWN_TOOLS: [&str; 30] = [
    "Read",
    "Write",
    "Edit",
    "MultiEdit",
    "Bash",
    "BashOutput",
    "KillShell",
    "Grep",
    "Glob",
    "LS",
    "Task",
    "WebFetch",
    "WebSearch",
    "NotebookEdit",
    "NotebookRead",
    "TodoWrite",
    "ExitPlanMode",
    "EnterPlanMode",
    "Skill",
    "SlashCommand",
    "shell",
    "exec_command",
    "apply_patch",
    "update_plan",
    "view_image",
    "read_file",
    "write_file",
    "edit_file",
    "web_search",
    "spawn_agent",
  ];
  if KNOWN_TOOLS.contains(&name) {
    return name.to_owned();
  }
  let identifier_like =
    !name.is_empty() && name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'));
  if !identifier_like || mask_text(name) != name {
    return "その他の道具".to_owned();
  }
  public_text(name)
}
