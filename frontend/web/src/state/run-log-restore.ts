// Route Handler が返した追記分の JSON を、画面の状態の型へ復元する。
//
// proto の JSON 表現は int64 を文字列で表すことがあるため、数値と数値の文字列の
// 両方を受けます。復元は検証だけを行い、公開射影の保証が無い応答の縮退は
// 取得側の境界で別に行います（degradeUnguaranteedUpdates）。

import type { RunUpdates } from "./run-log-stream";

// proto の JSON 表現は int64 を文字列で表すことがあるため、数値と数値の文字列の両方を受ける。
const toNumber = (value: unknown, what: string): number => {
  if (value === undefined || value === null) {
    return 0;
  }
  const number = typeof value === "number" ? value : typeof value === "string" ? Number(value) : Number.NaN;
  if (!Number.isFinite(number)) {
    throw new Error(`追記分の応答の ${what} が数値ではありません。`);
  }
  return number;
};

const toOptionalDate = (value: unknown): Date | undefined => {
  if (value === undefined || value === null) {
    return undefined;
  }
  const date = typeof value === "string" ? new Date(value) : undefined;
  if (date === undefined || Number.isNaN(date.getTime())) {
    throw new Error("追記分の応答の更新時刻が時刻ではありません。");
  }
  return date;
};

const toRecord = (value: unknown, what: string): Record<string, unknown> => {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error(`追記分の応答の ${what} が不正です。`);
  }
  return value as Record<string, unknown>;
};

/**
 * Route Handler が返す GetRunUpdatesResponse.toJSON の JSON を復元する。
 * proto の JSON 表現は既定値の項目（reset=false、空の行、0件）を省くため、省かれた項目は既定値にする。
 */
/**
 * 公開射影の保証が無い追記分を、最小表示へ縮退させる（issue #80 A1）。
 *
 * 旧 BFF の応答では、行の本文と直近の道具名と記録の JSON を表示へ出しません。
 * v1 風の応答の記録の種類とステップも、未保証のため表示へ出しません。
 * 行数・位置・活動件数・版交渉の項目は保ちます。復元そのもの（restoreRunUpdates）は
 * 検証だけを行い、この縮退は取得側の境界で別に行います。
 *
 * 既知の v1 の応答については、窓のメタデータ（世代・reset・位置・取得成功時刻）も
 * 保ちません。未保証の窓を確定すると、表示済みの行と鮮度まで新しい世代へ
 * 置き換わってしまうためです。版交渉の項目だけを残し、状態の更新では世代の
 * 不一致として扱わせ、確定済みの表示と鮮度を保ちます。
 */
export function degradeUnguaranteedUpdates(updates: RunUpdates): RunUpdates {
  const degraded: RunUpdates = {
    ...updates,
    lines: updates.lines.map((line) => ({ ...line, text: "" })),
    // v1 風の応答でも、未保証の記録の種類（kind）とステップは描画しません。位置と
    // 大きさだけを残し、種類は表示側の固定の「記録」へ、ステップは省略へ落とします。
    records: updates.records?.map((record) => ({ ...record, json: "", kind: "", step: "" })),
    activity: { ...updates.activity, latestTool: undefined },
  };
  if (updates.recordVersion !== 1) {
    return degraded;
  }
  return {
    ...degraded,
    epoch: 0,
    reset: false,
    records: [],
    oldestSequence: 0,
    nextSequence: 0,
    historyOmitted: undefined,
    lastSuccessAt: undefined,
    tailUnconfirmed: false,
  };
}

export function restoreRunUpdates(json: unknown): RunUpdates {
  const raw = toRecord(json, "本体");
  const lines = raw.lines ?? [];
  if (!Array.isArray(lines)) {
    throw new Error("追記分の応答の行が配列ではありません。");
  }
  const activity = raw.activity === undefined ? {} : toRecord(raw.activity, "活動の印");
  const latestTool = activity.latestTool;
  if (latestTool !== undefined && typeof latestTool !== "string") {
    throw new Error("追記分の応答の道具名が文字列ではありません。");
  }
  const restored: RunUpdates = {
    epoch: toNumber(raw.epoch, "世代"),
    reset: raw.reset === true,
    lines: lines.map((line) => {
      const record = toRecord(line, "行");
      const text = record.text ?? "";
      if (typeof text !== "string") {
        throw new Error("追記分の応答の行の本文が文字列ではありません。");
      }
      return { sequence: toNumber(record.sequence, "行の番号"), text };
    }),
    activity: {
      latestTool,
      toolUseCount: toNumber(activity.toolUseCount, "道具の呼び出しの件数"),
      updatedAt: toOptionalDate(activity.updatedAt),
    },
    logsRemoved: raw.logsRemoved === true,
  };
  // v1 の項目は、応答に現れたときだけ復元する（issue #80 A1）。v0 の応答の形は変えない。
  if (raw.recordVersion !== undefined) {
    restored.recordVersion = toNumber(raw.recordVersion, "記録の版");
  }
  if (raw.records !== undefined) {
    if (!Array.isArray(raw.records)) {
      throw new Error("追記分の応答の記録が配列ではありません。");
    }
    restored.records = raw.records.map((value) => {
      const record = toRecord(value, "記録");
      const source = record.source ?? "";
      const kind = record.kind ?? "";
      const step = record.step ?? "";
      const json = record.redactedJson ?? "";
      if (typeof source !== "string" || typeof kind !== "string" || typeof step !== "string" || typeof json !== "string") {
        throw new Error("追記分の応答の記録の項目が文字列ではありません。");
      }
      return {
        sequence: toNumber(record.sequence, "記録の番号"),
        source,
        kind,
        step,
        recordedAt: toOptionalDate(record.recordedAt),
        timeApproximate: record.timeApproximate === true,
        json,
        truncated: record.truncated === true,
        wireSize: toNumber(record.wireSize, "記録の大きさ"),
      };
    });
  }
  if (raw.oldestSequence !== undefined) {
    restored.oldestSequence = toNumber(raw.oldestSequence, "最古の番号");
  }
  if (raw.nextSequence !== undefined) {
    restored.nextSequence = toNumber(raw.nextSequence, "末尾の番号");
  }
  if (raw.historyOmitted !== undefined) {
    restored.historyOmitted = raw.historyOmitted === true;
  }
  if (raw.lastSuccessAt !== undefined) {
    restored.lastSuccessAt = toOptionalDate(raw.lastSuccessAt);
  }
  if (raw.tailUnconfirmed !== undefined) {
    restored.tailUnconfirmed = raw.tailUnconfirmed === true;
  }
  return restored;
}
