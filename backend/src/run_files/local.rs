//! ローカルのファイルシステムへの操作を閉じ込める（issue #281 フェーズ 1）。
//!
//! run の置き場を直接読む `std::fs` の呼び出しは、このモジュールだけに置きます。
//! 呼び出し側はここを経由し、run 系のファイル操作を 1 か所へ集めます。

use std::{
  fs::{self, File, Metadata, ReadDir},
  io,
  path::Path,
};

/// ファイルを読み、UTF-8 の文字列にする。
pub(crate) fn read_to_string(path: &Path) -> io::Result<String> {
  fs::read_to_string(path)
}

/// ファイルを読み、生バイト列にする。
pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
  fs::read(path)
}

/// ディレクトリの列挙を開く。
pub(crate) fn read_dir(path: &Path) -> io::Result<ReadDir> {
  fs::read_dir(path)
}

/// パスのメタデータを読む。
pub(crate) fn metadata(path: &Path) -> io::Result<Metadata> {
  fs::metadata(path)
}

/// 実パスへ正規化する。
pub(crate) fn canonicalize(path: &Path) -> io::Result<std::path::PathBuf> {
  fs::canonicalize(path)
}

/// ファイルを読み取り専用で開く。
pub(crate) fn open(path: &Path) -> io::Result<File> {
  File::open(path)
}
