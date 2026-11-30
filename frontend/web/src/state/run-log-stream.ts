// run 詳細のログの追記分を、画面の状態へ適用する。
//
// 初期表示は RSC が GetRunDetail から得た log_tail の行です。開いている間は Route Handler
// （/api/runs/[slug]/updates）から追記分を取り、reset なら行を置き換え、そうでなければ末尾へ足す。
// 続きの位置（世代と最後の行の番号）は、backend が返した値だけから作る。
//
// 生成コード（src/proto/taktdash.ts）の fromJSON は @grpc/grpc-js を値として読み込むため、
// ブラウザ側のバンドルへ持ち込めない。応答の JSON はここで復元する。

import { formatClock } from "./format";

/** 画面が保持する行の上限。backend が番号付きで保持する行の上限と同じです。 */
export const MAX_RUN_LOG_LINES = 200;

/** 応答1回分に含まれる記録の大きさの合計の上限。backend の窓のバイト上限と同じです。 */
export const MAX_RUN_LOG_WIRE_BYTES = 508 * 1024;

/** 前回受け取った行の位置。 */
export type RunLogCursor = {
  epoch: number;
  sequence: number;
};

/** 画面に出す1行。番号は backend から届いた行だけが持つ。 */
export type RunLogLineView = {
  sequence?: number;
  text: string;
};

/** v1 の記録1件（issue #80 A1）。 */
export type RunRecordView = {
  sequence: number;
  source: string;
  kind: string;
  step: string;
  recordedAt: Date | undefined;
  timeApproximate: boolean;
  json: string;
  truncated: boolean;
  wireSize: number;
};

/** セッションログからの活動の印。 */
export type RunSessionActivityView = {
  latestTool: string | undefined;
  toolUseCount: number;
  updatedAt: Date | undefined;
};

/** run 詳細のログの節の状態。 */
export type RunLogView = {
  lines: readonly RunLogLineView[];
  // 位置を持たない間は、次の取得で全体を受け取る。
  cursor: RunLogCursor | undefined;
  activity: RunSessionActivityView | undefined;
  logsRemoved: boolean;
  // v1 の状態（issue #80 A1）。v0 の間は持たない。
  recordVersion?: number;
  lastSuccessAt?: Date;
  tailUnconfirmed?: boolean;
  historyOmitted?: boolean;
  // 未知の版への応答を受けたため、次の取得だけ位置なしの v0 で問い合わせる。
  versionProbe?: boolean;
  // 未知の版が v0 の問い合わせでも続いたため、版非対応として自動取得を止める。
  unsupportedVersion?: boolean;
};

/** 次の取得で要求する記録の版。未知版の探りと、v0 で確定した後は 0、それ以外は 1 です。 */
export function runLogRequestVersion(view: RunLogView): number {
  if (view.versionProbe === true || view.recordVersion === 0) {
    return 0;
  }
  return 1;
}

/** Route Handler から届いた追記分。 */
export type RunUpdates = {
  epoch: number;
  reset: boolean;
  lines: readonly { sequence: number; text: string }[];
  activity: RunSessionActivityView;
  logsRemoved: boolean;
  // v1 の項目（issue #80 A1）。v0 の応答には現れない。
  recordVersion?: number;
  records?: readonly RunRecordView[];
  oldestSequence?: number;
  nextSequence?: number;
  historyOmitted?: boolean;
  lastSuccessAt?: Date;
  tailUnconfirmed?: boolean;
};

export function initialRunLogView(logTail: string, logsRemoved: boolean): RunLogView {
  return {
    lines: logTail === "" ? [] : logTail.split("\n").map((text) => ({ text })),
    cursor: undefined,
    activity: undefined,
    logsRemoved,
  };
}

/** 追記分を適用した新しい状態を返す。元の状態は変えない。 */
export function applyRunUpdates(view: RunLogView, updates: RunUpdates): RunLogView {
  const version = updates.recordVersion;
  if (version !== undefined && version !== 0 && version !== 1) {
    // 未知の版。応答の中身は取り込まず、位置なしの v0 で一度だけ問い合わせます。
    // v0 でも未知の版が続いたら、確認済みの表示を保って版非対応にします。
    if (updates.logsRemoved) {
      return { ...view, lines: [], cursor: undefined, logsRemoved: true, tailUnconfirmed: false };
    }
    if (view.versionProbe === true) {
      return { ...view, versionProbe: false, unsupportedVersion: true };
    }
    return { ...view, cursor: undefined, versionProbe: true, logsRemoved: updates.logsRemoved };
  }
  if (version === 1) {
    return applyRecordUpdates(view, updates);
  }
  // v0 の応答（版の項目が無い応答を含みます）。
  if (view.recordVersion === 1 && view.cursor !== undefined && view.versionProbe !== true) {
    // 確定した v1 の位置へ宛てた応答で版が変わったため、この応答は捨てて
    // 位置なしで取り直してから v0 の窓へ切り替えます。logsRemoved だけは先に適用します。
    if (updates.logsRemoved) {
      return { ...view, lines: [], cursor: undefined, logsRemoved: true, recordVersion: 0, tailUnconfirmed: false };
    }
    return { ...view, cursor: undefined, recordVersion: 0, logsRemoved: updates.logsRemoved };
  }
  const merged = updates.reset ? updates.lines : [...view.lines, ...updates.lines];
  const last = updates.lines.at(-1);
  let cursor: RunLogCursor | undefined;
  if (last !== undefined) {
    cursor = { epoch: updates.epoch, sequence: last.sequence };
  } else if (!updates.reset) {
    cursor = view.cursor;
  }
  return {
    ...view,
    lines: merged.slice(Math.max(0, merged.length - MAX_RUN_LOG_LINES)),
    cursor,
    activity: updates.activity,
    logsRemoved: updates.logsRemoved,
    recordVersion: 0,
    versionProbe: false,
    historyOmitted: updates.historyOmitted ?? (updates.reset ? false : view.historyOmitted),
  };
}

/** 応答を確定できなかったため、確認済みの表示と省略注記を保ったまま位置なしで取り直す。 */
function refetchWithoutCursor(view: RunLogView, updates: RunUpdates): RunLogView {
  return { ...view, cursor: undefined, activity: updates.activity };
}

/**
 * v1 の記録を、ログの行の文字列にする（issue #80 A1）。
 *
 * 用途の見分けは proto の record source に基づきます。ローカル本体（body）は従来形式
 * （ISO時刻＋分類＋step）の1行だけを描画し、構造化した JSON は出しません。遠隔
 * （remote）の記録時刻は従来どおり時計形式です。付随・セッション（session）と
 * 出所が分からない記録は、推定でログへ昇格させず、行にしません。公開項目が欠けて
 * いれば、原文や未保証の内容で補わず、欠けた項目を省いた固定の形にします。
 */
function recordLineText(record: RunRecordView): string | undefined {
  if (record.source !== "body" && record.source !== "remote") {
    return undefined;
  }
  const time =
    record.recordedAt === undefined
      ? ""
      : record.source === "remote"
        ? formatClock(record.recordedAt)
        : record.recordedAt.toISOString();
  const kind = record.kind === "" ? "記録" : record.kind;
  return [time, kind, record.step].filter((part) => part !== "").join(" ");
}

/** 世代・番号・大きさとして採用できる、安全な非負整数かどうか。 */
const isSafeCount = (value: number): boolean => Number.isSafeInteger(value) && value >= 0;

/** v1（記録の窓）の追記分を適用する。行・位置・省略注記は、応答が確定できたときに
 * 一括で置き換えます。欠番や重複がある応答、位置を飛ばす空の差分、次の位置が無い
 * 非空の差分、件数や大きさの上限を超える応答は捨てて位置なしで取り直します。
 * 末尾未確認の間は確認済みの行と位置を保ちます。 */
function applyRecordUpdates(view: RunLogView, updates: RunUpdates): RunLogView {
  if (updates.logsRemoved) {
    return {
      ...view,
      lines: [],
      cursor: undefined,
      activity: updates.activity,
      logsRemoved: true,
      recordVersion: 1,
      tailUnconfirmed: false,
      versionProbe: false,
    };
  }
  if (updates.tailUnconfirmed === true) {
    return {
      ...view,
      activity: updates.activity,
      logsRemoved: updates.logsRemoved,
      recordVersion: 1,
      tailUnconfirmed: true,
      versionProbe: false,
    };
  }
  const records = updates.records ?? [];
  const sequences = records.map((record) => record.sequence);
  const consecutive = sequences.every((sequence, index) => index === 0 || sequence === sequences[index - 1] + 1);
  if (!consecutive) {
    return refetchWithoutCursor(view, updates);
  }
  // 世代・番号・大きさが安全な非負整数でない応答と、件数と大きさの上限を超える
  // 応答は採用しません。
  const countsValid =
    isSafeCount(updates.epoch) &&
    (updates.oldestSequence === undefined || isSafeCount(updates.oldestSequence)) &&
    (updates.nextSequence === undefined || isSafeCount(updates.nextSequence)) &&
    records.every((record) => isSafeCount(record.sequence) && isSafeCount(record.wireSize));
  const wireBytes = records.reduce((sum, record) => sum + record.wireSize, 0);
  if (!countsValid || records.length > MAX_RUN_LOG_LINES || wireBytes > MAX_RUN_LOG_WIRE_BYTES) {
    return refetchWithoutCursor(view, updates);
  }
  const recordLines: RunLogLineView[] = [];
  for (const record of records) {
    const text = recordLineText(record);
    if (text !== undefined) {
      recordLines.push({ sequence: record.sequence, text });
    }
  }
  if (updates.reset) {
    if (records.length > 0) {
      // 非空の reset は最古と末尾の両方を持ち、件数がその範囲と一致しなければ
      // 採用しません。
      if (updates.oldestSequence === undefined || updates.nextSequence === undefined) {
        return refetchWithoutCursor(view, updates);
      }
      if (sequences[0] !== updates.oldestSequence || sequences.at(-1) !== updates.nextSequence) {
        return refetchWithoutCursor(view, updates);
      }
      if (records.length !== updates.nextSequence - updates.oldestSequence + 1) {
        return refetchWithoutCursor(view, updates);
      }
    }
    // 空の reset では省略された nextSequence を 0 として、新しい世代の空窓を確定します。
    const next = updates.nextSequence ?? sequences.at(-1) ?? 0;
    return {
      ...view,
      lines: recordLines,
      cursor: { epoch: updates.epoch, sequence: next },
      activity: updates.activity,
      logsRemoved: updates.logsRemoved,
      recordVersion: 1,
      lastSuccessAt: updates.lastSuccessAt ?? view.lastSuccessAt,
      tailUnconfirmed: false,
      historyOmitted: updates.historyOmitted ?? false,
      versionProbe: false,
    };
  }
  const cursor = view.cursor;
  if (cursor === undefined || cursor.epoch !== updates.epoch) {
    return refetchWithoutCursor(view, updates);
  }
  if (records.length > 0) {
    if (sequences[0] !== cursor.sequence + 1) {
      return refetchWithoutCursor(view, updates);
    }
    // 非空の差分は次の位置を必ず持ち、最後の記録と一致しなければ採用しません。
    if (updates.nextSequence === undefined || sequences.at(-1) !== updates.nextSequence) {
      return refetchWithoutCursor(view, updates);
    }
  } else if (updates.nextSequence !== undefined && updates.nextSequence !== cursor.sequence) {
    // 空の差分は位置を進めません。次の位置が省略された場合は現在の位置を保ちます。
    return refetchWithoutCursor(view, updates);
  }
  const next = updates.nextSequence ?? cursor.sequence;
  return {
    ...view,
    lines: [...view.lines, ...recordLines].slice(Math.max(0, view.lines.length + recordLines.length - MAX_RUN_LOG_LINES)),
    cursor: { epoch: updates.epoch, sequence: next },
    activity: updates.activity,
    logsRemoved: updates.logsRemoved,
    recordVersion: 1,
    lastSuccessAt: updates.lastSuccessAt ?? view.lastSuccessAt,
    tailUnconfirmed: false,
    historyOmitted: updates.historyOmitted ?? view.historyOmitted,
    versionProbe: false,
  };
}

/** 追記分を返す Route Handler の URL。位置が無ければ問い合わせを付けない。 */
export function runUpdatesUrl(runSlug: string, cursor: RunLogCursor | undefined): string {
  const base = `/api/runs/${encodeURIComponent(runSlug)}/updates`;
  if (cursor === undefined) {
    return base;
  }
  const params = new URLSearchParams({ epoch: String(cursor.epoch), after: String(cursor.sequence) });
  return `${base}?${params.toString()}`;
}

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
 */
export function degradeUnguaranteedUpdates(updates: RunUpdates): RunUpdates {
  return {
    ...updates,
    lines: updates.lines.map((line) => ({ ...line, text: "" })),
    // v1 風の応答でも、未保証の記録の種類（kind）とステップは描画しません。位置と
    // 大きさだけを残し、種類は表示側の固定の「記録」へ、ステップは省略へ落とします。
    records: updates.records?.map((record) => ({ ...record, json: "", kind: "", step: "" })),
    activity: { ...updates.activity, latestTool: undefined },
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
