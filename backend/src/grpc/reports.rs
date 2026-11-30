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

use crate::model::ReportEntry;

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

/// 名前が予約済みの別名の綴り（`td-report-<32桁>-<32桁>.md`）かどうか。
pub(super) fn is_reserved_alias(name: &str) -> bool {
  let Some(rest) = name.strip_prefix(ALIAS_PREFIX).and_then(|rest| rest.strip_suffix(".md")) else {
    return false;
  };
  let Some((boot, item)) = rest.split_once('-') else {
    return false;
  };
  let hex =
    |part: &str| part.len() == 32 && part.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
  hex(boot) && hex(item)
}

/// 公開してよい相対名か。検証済みのドメイン型を通る名前だけを一覧へ載せます。
fn is_publishable(name: &str) -> bool {
  crate::domain::ReportFilename::try_from(name).is_ok()
}

/// そのまま公開できる名前か。単一要素で、予約済みの綴りでない名前だけです。
fn publishes_as_itself(name: &str) -> bool {
  !name.contains('/') && !is_reserved_alias(name)
}

/// 1つの run の現在の公開一覧と、退役済みの名前。
#[derive(Default)]
struct RunReports {
  /// 公開名 → 元の相対名。
  current:     HashMap<String, String>,
  /// 元の相対名 → 公開名（安定した別名の再利用に使う）。
  by_original: HashMap<String, String>,
  /// 二度と割り当てない名前（過去に発行した別名と衝突した綴り）。
  retired:     HashSet<String>,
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
  /// 前回の一覧で発行した別名は、実ファイルと衝突していない限り同じ対象へ再利用します。
  pub(super) fn publish(&self, project: &str, run_slug: &str, candidates: &[ReportEntry]) -> Vec<ReportEntry> {
    let key = (project.to_owned(), run_slug.to_owned());
    let mut runs = self.runs.lock().unwrap_or_else(|error| error.into_inner());
    let entry = runs.entry(key).or_default();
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
    valid
      .iter()
      .map(|report| ReportEntry {
        filename:   entry.by_original.get(report.filename.as_str()).cloned().unwrap_or_default(),
        size_bytes: report.size_bytes,
      })
      .collect()
  }

  /// 保存状態の一覧を、現在の公開一覧へ統合する形で公開する。
  ///
  /// 保存状態は詳細の検証済み一覧より古いことがあるため、ここでは既存の公開名を
  /// 取り消しません。新しく載った候補と、実ファイルと衝突した別名だけを更新します。
  /// 一覧の確定（掃除された run の失効を含む）は詳細側の `publish` が担います。
  pub(super) fn publish_merging(&self, project: &str, run_slug: &str, candidates: &[ReportEntry]) -> Vec<ReportEntry> {
    let key = (project.to_owned(), run_slug.to_owned());
    let mut runs = self.runs.lock().unwrap_or_else(|error| error.into_inner());
    let entry = runs.entry(key).or_default();
    let valid: Vec<&ReportEntry> = candidates.iter().filter(|report| is_publishable(&report.filename)).collect();
    let real_names: HashSet<&str> = valid.iter().map(|report| report.filename.as_str()).collect();
    // 実ファイルと衝突した別名は、統合でも退役させます。
    let colliding: Vec<String> = entry
      .current
      .keys()
      .filter(|published| real_names.contains(published.as_str()) && entry.current[*published] != **published)
      .cloned()
      .collect();
    for published in colliding {
      if let Some(original) = entry.current.remove(&published) {
        entry.by_original.remove(&original);
      }
      entry.retired.insert(published);
    }
    let mut published_list = Vec::with_capacity(valid.len());
    for report in &valid {
      let original = report.filename.as_str();
      let published = if publishes_as_itself(original) {
        entry.current.insert(original.to_owned(), original.to_owned());
        original.to_owned()
      } else if let Some(alias) = entry
        .by_original
        .get(original)
        .filter(|alias| !entry.retired.contains(*alias) && !real_names.contains(alias.as_str()))
      {
        entry.current.insert(alias.clone(), original.to_owned());
        alias.clone()
      } else {
        let mut alias = self.fresh_alias();
        while entry.retired.contains(&alias)
          || real_names.contains(alias.as_str())
          || entry.current.contains_key(&alias)
        {
          alias = self.fresh_alias();
        }
        entry.current.insert(alias.clone(), original.to_owned());
        entry.by_original.insert(original.to_owned(), alias.clone());
        alias
      };
      published_list.push(ReportEntry { filename: published, size_bytes: report.size_bytes });
    }
    published_list
  }

  /// 公開名を元の相対名へ解決する。現在の⼀覧に載っている名前だけが解決できます。
  pub(super) fn resolve(&self, project: &str, run_slug: &str, published: &str) -> Option<String> {
    let runs = self.runs.lock().unwrap_or_else(|error| error.into_inner());
    runs.get(&(project.to_owned(), run_slug.to_owned()))?.current.get(published).cloned()
  }

  /// その名前が現在の⼀覧の元の相対名かどうか。別名で公開した元の名前は、元の綴りのまま
  /// では取得できません（公開した名前だけが使えます）。
  pub(super) fn is_listed_original(&self, project: &str, run_slug: &str, name: &str) -> bool {
    let runs = self.runs.lock().unwrap_or_else(|error| error.into_inner());
    runs
      .get(&(project.to_owned(), run_slug.to_owned()))
      .is_some_and(|entry| entry.current.values().any(|original| original == name))
  }
}
