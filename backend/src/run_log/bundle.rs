//! `workflow-bundle/` に保存された実行時の workflow 定義を検証する（issue #280）。
//!
//! manifest と、manifest が指す定義オブジェクトは、run の保存場所の下に収まる実パス
//! からだけ読みます。シンボリックリンクで外を指すものは無いものとして扱います。
//! 定義オブジェクトの生バイト列の SHA-256 が manifest の宣言値と一致したときだけ、
//! 公開してよい定義として返します。manifest の全文、条件文、リソース本文は返しません。

use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::contained_path;
use crate::run_files::local;

const BUNDLE_DIRECTORY: &str = "workflow-bundle";
const MANIFEST_FILE: &str = "manifest.json";
const FORMAT_VERSION: u64 = 1;
/// 公開する定義の step 数の上限。壊れた bundle で応答が膨らむのを防ぎます。
const MAX_NODES: usize = 512;
/// 公開する規則の総数の上限。
const MAX_RULES: usize = 4096;
/// 読む manifest と定義オブジェクトの大きさの上限。壊れた bundle で保存場所の
/// 読み取りが膨らむのを防ぎます。
const MAX_BUNDLE_FILE_BYTES: u64 = 1024 * 1024;

/// 検証済み bundle の step 1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BundleNode {
  pub(crate) id:    String,
  pub(crate) name:  String,
  pub(crate) kind:  String,
  pub(crate) rules: Vec<BundleRule>,
}

/// 検証済み bundle の規則1件。条件文は持たない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BundleRule {
  pub(crate) rule_index:   u32,
  pub(crate) next:         Option<String>,
  pub(crate) return_value: Option<String>,
}

/// 保存場所で整合性を検証した bundle の定義。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedBundle {
  pub(crate) manifest_digest:    String,
  pub(crate) format_version:     u32,
  pub(crate) root_definition_id: String,
  pub(crate) start_id:           Option<String>,
  pub(crate) single_level:       bool,
  pub(crate) complete:           bool,
  pub(crate) nodes:              Vec<BundleNode>,
}

/// run の保存場所から bundle を読み、検証できた定義だけを返す。
pub(crate) fn read_verified_bundle(run_dir: &Path) -> Option<VerifiedBundle> {
  let bundle_dir = Path::new(BUNDLE_DIRECTORY);
  let manifest_path = contained_path(run_dir, &bundle_dir.join(MANIFEST_FILE)).ok().flatten()?;
  if local::metadata(&manifest_path).ok()?.len() > MAX_BUNDLE_FILE_BYTES {
    return None;
  }
  let manifest_bytes = local::read(&manifest_path).ok()?;
  let manifest: Value = serde_json::from_slice(&manifest_bytes).ok()?;
  let format_version =
    manifest.get("formatVersion").and_then(Value::as_u64).filter(|value| *value == FORMAT_VERSION)?;
  let root = manifest.get("root")?;
  let node_id = root.get("nodeId").and_then(Value::as_str).filter(|value| !value.is_empty())?.to_owned();
  let object = root.get("object").and_then(Value::as_str).filter(|value| !value.is_empty())?;
  let declared = root.get("sha256").and_then(Value::as_str).filter(|value| !value.is_empty())?;

  let object_path = bundle_relative_path(run_dir, object)?;
  if local::metadata(&object_path).ok()?.len() > MAX_BUNDLE_FILE_BYTES {
    return None;
  }
  let definition_bytes = local::read(&object_path).ok()?;
  if sha256_hex(&definition_bytes) != declared.to_ascii_lowercase() {
    return None;
  }
  let definition: Value = serde_json::from_slice(&definition_bytes).ok()?;
  let (nodes, single_level, complete) = parse_definition(&definition)?;
  let start_id =
    definition.get("initialStep").and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_owned);
  // manifest のダイジェストは、キー順に依存しない canonical JSON の SHA-256 です。
  let canonical_manifest = serde_json::to_vec(&manifest).ok()?;
  Some(VerifiedBundle {
    manifest_digest: sha256_hex(&canonical_manifest),
    format_version: u32::try_from(format_version).unwrap_or(0),
    root_definition_id: node_id,
    start_id,
    single_level,
    complete,
    nodes,
  })
}

/// manifest が指す定義オブジェクトの相対パスを、bundle の下に収まる実パスへ解決する。
fn bundle_relative_path(run_dir: &Path, object: &str) -> Option<PathBuf> {
  let relative = Path::new(object);
  if relative.is_absolute()
    || relative.components().any(|component| !matches!(component, std::path::Component::Normal(_)))
  {
    return None;
  }
  contained_path(run_dir, &Path::new(BUNDLE_DIRECTORY).join(relative)).ok().flatten()
}

/// 定義オブジェクトから、公開してよい step と規則だけを取り出す。
fn parse_definition(definition: &Value) -> Option<(Vec<BundleNode>, bool, bool)> {
  let steps = definition.get("steps")?.as_array()?;
  if steps.is_empty() || steps.len() > MAX_NODES {
    return None;
  }
  let mut nodes = Vec::with_capacity(steps.len());
  let mut total_rules = 0usize;
  let mut single_level = true;
  let mut complete = true;
  for step in steps {
    let id = step.get("name").and_then(Value::as_str).filter(|value| !value.is_empty())?.to_owned();
    let name = id.clone();
    let kind = step.get("kind").and_then(Value::as_str).filter(|value| !value.is_empty())?.to_owned();
    if step.get("parallel").is_some() || step.get("parent").is_some() || step.get("stack").is_some() {
      single_level = false;
      complete = false;
    }
    let mut rules = Vec::new();
    if let Some(items) = step.get("rules").and_then(Value::as_array) {
      for (index, rule) in items.iter().enumerate() {
        let Some(rule_index) = u32::try_from(index).ok() else {
          complete = false;
          break;
        };
        let next = rule.get("next").and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_owned);
        let return_value =
          rule.get("returnValue").and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_owned);
        if next.is_none() && return_value.is_none() {
          complete = false;
        }
        rules.push(BundleRule { rule_index, next, return_value });
        total_rules += 1;
        if total_rules > MAX_RULES {
          return None;
        }
      }
    } else {
      complete = false;
    }
    nodes.push(BundleNode { id, name, kind, rules });
  }
  Some((nodes, single_level, complete))
}

fn sha256_hex(bytes: &[u8]) -> String {
  let digest = Sha256::digest(bytes);
  let mut out = String::with_capacity(digest.len() * 2);
  for byte in digest {
    use std::fmt::Write as _;
    let _ = write!(&mut out, "{byte:02x}");
  }
  out
}
