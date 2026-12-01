//! レポート名の公開レジストリ（issue #80 A1）。
//!
//! 一覧で検証した相対名だけを公開します。親ディレクトリを含む名前や予約済みの綴りの名前は、
//! 起動ごとに変わる接頭辞を持つ平坦な別名で公開します。別名は (プロジェクト, run) ごとに
//! 記録し、一覧に載っている間だけ解決できます。衝突した別名と、掃除された run の別名は
//! 退役させ、同じ綴りを再び割り当てません。

use std::{
  collections::{HashMap, HashSet},
  sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
  },
  time::{SystemTime, UNIX_EPOCH},
};

use crate::{domain::ServerHost, model::ReportEntry};

/// 別名の予約接頭辞。
const ALIAS_PREFIX: &str = "td-report-";

/// 32 桁の小文字 16 進文字列を、時刻とカウンタから決まる値で作る。
fn hex32(seed: u64, counter: u64) -> String {
  let mut state = seed ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);
  let mut next = move || {
    state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
  };
  format!("{:016x}{:016x}", next(), next())
}

/// 公開してよい相対名か。検証済みのドメイン型を通る名前だけを一覧へ載せます。
fn is_publishable(name: &str) -> bool {
  crate::domain::ReportFilename::try_from(name).is_ok()
}

/// そのまま公開できる名前を定める固定の許可表。親ディレクトリを含む完全な相対名が
/// 一項目と完全一致した場合だけ、その名前を公開します。パターンは使いません。
/// 予約接頭辞の名前は許可表に登録しません。初期の許可表は plan.md の1件です。
const SELF_PUBLISHED_NAMES: [&str; 1] = ["plan.md"];

/// そのまま公開できる名前か。固定の許可表に完全一致する名前だけです。
fn publishes_as_itself(name: &str) -> bool {
  SELF_PUBLISHED_NAMES.contains(&name)
}

/// 1つの run の現在の公開一覧と、退役済みの名前。
#[derive(Default)]
struct RunReports {
  /// 公開名 → 元の相対名。
  current:            HashMap<String, String>,
  /// 元の相対名 → 公開名（安定した別名の再利用に使う）。
  by_original:        HashMap<String, String>,
  /// 二度と割り当てない名前（過去に発行した別名と衝突した綴り）。
  retired:            HashSet<String>,
  /// 直近の検証済み一覧に載っていた元の相対名。検証済み一覧を受けた run では、
  /// 保存状態の候補はこの集合にあるものだけを現在の⼀覧へ反映します。
  verified_originals: HashSet<String>,
  /// 検証済み一覧を一度でも受けたか。
  has_verified:       bool,
  /// この一覧を公開したときの所属。所属が切り替わったら、この run の別名は解決に
  /// 使わず破棄します（issue #281 設計書 §3.3）。
  host:               Option<ServerHost>,
}

/// サービスの間だけ生きる公開レジストリ。再起動すると一覧も別名も消えます。
pub(super) struct ReportRegistry {
  boot:    String,
  counter: AtomicU64,
  runs:    Mutex<HashMap<(String, String), RunReports>>,
}

impl ReportRegistry {
  pub(super) fn new() -> Self {
    let seed = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map(|elapsed| elapsed.as_nanos() as u64 ^ u64::from(std::process::id()).rotate_left(32))
      .unwrap_or(0);
    ReportRegistry { boot: hex32(seed, 0), counter: AtomicU64::new(1), runs: Mutex::new(HashMap::new()) }
  }

  fn fresh_alias(&self) -> String {
    let counter = self.counter.fetch_add(1, Ordering::Relaxed);
    let seed = SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_nanos() as u64).unwrap_or(counter);
    format!("{ALIAS_PREFIX}{}-{}.md", self.boot, hex32(seed ^ counter.rotate_left(17), counter))
  }

  /// 検証済みの一覧を公開し、公開名に置き換えた一覧を返す。
  ///
  /// `candidates` は元の相対名と大きさです。検証を通らない候補は一覧から落とします。
  /// 同じ所属世代で前回の一覧に発行した別名は、実ファイルと衝突していない限り同じ対象へ
  /// 再利用します。所属世代が切り替わった場合は旧世代の別名を引き継がず退役させます
  /// （issue #281 設計書 §3.3）。
  pub(super) fn publish(
    &self,
    project: &str,
    run_slug: &str,
    host: &ServerHost,
    candidates: &[ReportEntry],
  ) -> Vec<ReportEntry> {
    let key = (project.to_owned(), run_slug.to_owned());
    let mut runs = self.runs.lock().unwrap_or_else(|error| error.into_inner());
    let entry = runs.entry(key).or_default();
    if entry.host.as_ref().is_some_and(|known| known != host) {
      for published in entry.by_original.values() {
        entry.retired.insert(published.clone());
      }
      entry.current.clear();
      entry.by_original.clear();
      entry.verified_originals.clear();
      entry.has_verified = false;
    }
    entry.host = Some(host.clone());
    let valid: Vec<&ReportEntry> = candidates.iter().filter(|report| is_publishable(&report.filename)).collect();
    let real_names: HashSet<&str> = valid.iter().map(|report| report.filename.as_str()).collect();
    let mut current: HashMap<String, String> = HashMap::new();
    let mut by_original: HashMap<String, String> = HashMap::new();
    for report in &valid {
      let original = report.filename.as_str();
      let published = if publishes_as_itself(original) {
        original.to_owned()
      } else {
        let reusable = entry.by_original.get(original).filter(|alias| {
          !entry.retired.contains(*alias) && !real_names.contains(alias.as_str()) && !current.contains_key(*alias)
        });
        match reusable {
          | Some(alias) => alias.clone(),
          | None => {
            let mut alias = self.fresh_alias();
            while entry.retired.contains(&alias) || real_names.contains(alias.as_str()) || current.contains_key(&alias)
            {
              alias = self.fresh_alias();
            }
            alias
          },
        }
      };
      current.insert(published.clone(), original.to_owned());
      by_original.insert(original.to_owned(), published);
    }
    // 前回の一覧から外れた公開名と、実ファイルと衝突した別名は退役させ、二度と割り当てない。
    let previous = std::mem::take(&mut entry.by_original);
    for (original, published) in &previous {
      if by_original.get(original) != Some(published) || real_names.contains(published.as_str()) {
        entry.retired.insert(published.clone());
      }
    }
    entry.current = current;
    entry.by_original = by_original;
    entry.has_verified = true;
    entry.verified_originals = entry.by_original.keys().cloned().collect();
    valid
      .iter()
      .map(|report| ReportEntry {
        filename:   entry.by_original.get(report.filename.as_str()).cloned().unwrap_or_default(),
        size_bytes: report.size_bytes,
      })
      .collect()
  }

  /// 保存状態の一覧を、概要の表示候補として返す。
  ///
  /// 保存状態は詳細の検証済み一覧より古いことがあるため、ここでは既存の公開名を
  /// 取り消しません（実ファイルと衝突した別名の退役だけは行います）。検証済み一覧を
  /// まだ持たない run では、候補を取得権として登録しません。一覧の確定（掃除された
  /// run の失効を含む）と取得権の登録は詳細側の `publish` が担います。
  pub(super) fn publish_merging(
    &self,
    project: &str,
    run_slug: &str,
    host: &ServerHost,
    candidates: &[ReportEntry],
  ) -> Vec<ReportEntry> {
    let key = (project.to_owned(), run_slug.to_owned());
    let mut runs = self.runs.lock().unwrap_or_else(|error| error.into_inner());
    let entry = runs.entry(key).or_default();
    if entry.host.as_ref().is_some_and(|known| known != host) {
      // 所属が切り替わったら旧世代の別名と検証済み一覧を破棄し、概要の一覧へ
      // 旧世代の公開別名を復活させない（issue #281 設計書 §3.3）。
      for published in entry.by_original.values() {
        entry.retired.insert(published.clone());
      }
      entry.current.clear();
      entry.by_original.clear();
      entry.verified_originals.clear();
      entry.has_verified = false;
      entry.host = Some(host.clone());
    }
    let valid: Vec<&ReportEntry> = candidates.iter().filter(|report| is_publishable(&report.filename)).collect();
    let real_names: HashSet<&str> = valid.iter().map(|report| report.filename.as_str()).collect();
    // 実ファイルと衝突した別名は、検証済み・未検証を問わず、応答を返す前に退役
    // させます。検証済み一覧の別名も、後から現れた実ファイルと衝突したら解決権を
    // 失います（issue #80 A1）。
    let colliding: Vec<String> = entry
      .current
      .keys()
      .filter(|published| real_names.contains(published.as_str()) && entry.current[*published] != **published)
      .cloned()
      .collect();
    for published in colliding {
      if let Some(original) = entry.current.remove(&published) {
        entry.by_original.remove(&original);
        entry.verified_originals.remove(&original);
      }
      entry.retired.insert(published);
    }
    // 検証済み一覧を受けた run では、保存状態（失効した旧 snapshot）の候補で現在の
    // 一覧や解決権を復活させません。検証済み一覧に載っている候補だけを、現在の
    // 公開名で返します。一覧の確定は詳細側の `publish` だけが担います。
    if entry.has_verified {
      return valid
        .iter()
        .filter(|report| entry.verified_originals.contains(report.filename.as_str()))
        .filter_map(|report| {
          entry
            .by_original
            .get(report.filename.as_str())
            .map(|published| ReportEntry { filename: published.clone(), size_bytes: report.size_bytes })
        })
        .collect();
    }
    // 未検証の保存状態は表示候補だけを返し、取得権は登録しません。許可表の名前は
    // そのまま表示し、それ以外の候補は取得できない固定表示（空の名前）で返します。
    // 照会のたびに新しい別名は作りません。本文の解決は詳細の検証済み一覧
    // （`publish`）が担い、検証済み一覧を経るまで本文は固定の不在です
    // （issue #80 A1）。
    valid
      .iter()
      .map(|report| {
        let published =
          if publishes_as_itself(report.filename.as_str()) { report.filename.clone() } else { String::new() };
        ReportEntry { filename: published, size_bytes: report.size_bytes }
      })
      .collect()
  }

  /// 公開名を元の相対名へ解決する。現在の世代の⼀覧に載っている名前だけが解決できます。
  ///
  /// 所属（ローカルで読めるか、どの接続先か）が公開時と変わっていたら、その run の
  /// 旧世代の別名を破棄して `None` を返します。所属をまたいで別名を引き継ぎません
  /// （issue #281 設計書 §3.3）。
  pub(super) fn resolve(&self, project: &str, run_slug: &str, host: &ServerHost, published: &str) -> Option<String> {
    let key = (project.to_owned(), run_slug.to_owned());
    let mut runs = self.runs.lock().unwrap_or_else(|error| error.into_inner());
    let entry = runs.get_mut(&key)?;
    let same_generation = entry.host.as_ref() == Some(host);
    if !same_generation {
      runs.remove(&key);
      return None;
    }
    entry.current.get(published).cloned()
  }
}
