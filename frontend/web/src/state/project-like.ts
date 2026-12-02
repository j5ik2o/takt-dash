import type { Project } from "../proto/taktdash";

// 同時実行上限を持たない・不明なプロジェクトを、上限を参照しない画面の関数へ渡すための型。
// 上限が既知なら number（proto の値または検証済みの RunLimit）、不明なら undefined。
export type ProjectLike = Omit<Project, "concurrency"> & {
  concurrency?: number;
  concurrencyUnknown?: boolean;
  fileHost?: string;
  restoredFromCache?: boolean;
  persistedAt?: Date;
};
