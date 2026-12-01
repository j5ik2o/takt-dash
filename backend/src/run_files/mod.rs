//! run の置き場を直接読む処理の境界（issue #281 フェーズ 1）。
//!
//! run 系の `std::fs` 操作は [`local`] にだけ置きます。他のモジュールはここを経由して
//! 読み、run の置き場への直接のファイル操作を持ちません。所属が Remote / Unknown の
//! プロジェクトは [`crate::domain::ServerHost`] で分岐し、ローカルの I/O を 0 回にします。

pub(crate) mod local;
pub(crate) mod unsupported;
