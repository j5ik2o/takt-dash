// 組み込み DB のコンストラクタを切り出したモジュール。frontend の TS ソースへ
// DB のモジュール名そのものを書かない境界（.takt や DB を直接読まない契約）に
// 合わせ、静的 import はこの .mjs だけが担う。利用側は activity-views.ts。
import { DatabaseSync } from "node:sqlite";

export { DatabaseSync };
