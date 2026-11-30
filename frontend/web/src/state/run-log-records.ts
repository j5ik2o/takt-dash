// v1（記録の窓）の追記分を、画面の状態へ適用する（issue #80 A1）。
//
// 記録の並びを検査し、reset なら窓を置き換え、差分なら確定した窓へ足します。
// 検査を通らない応答と、位置を飛ばす差分は採用せず、表示と省略注記を保って
// 位置なしで取り直します。末尾未確認の間は確認済みの行と位置を保ちます。
// v0 で確定した表示への v1 の応答は、切替待ちの扱いを含めてここで閉じます。

import { formatClock } from "./format";
import {
  MAX_RECORD_WIRE_BYTES,
  MAX_RUN_LOG_LINES,
  MAX_RUN_LOG_WIRE_BYTES,
  type RunLogLineView,
  type RunLogView,
  type RunRecordView,
  type RunUpdates,
} from "./run-log-stream";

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

/** 検査を通った v1 の記録の並びと、表示行への変換結果。 */
type PreparedRecords = {
  records: readonly RunRecordView[];
  sequences: readonly number[];
  lines: RunLogLineView[];
};

/** v1 の記録の並びを検査し、表示行へ変換する。欠番や重複がある並び、世代・番号・
 * 大きさが安全な非負整数でない応答、件数や大きさの上限を超える応答は採用できない
 * ため undefined を返します。 */
function prepareRecords(updates: RunUpdates): PreparedRecords | undefined {
  const records = updates.records ?? [];
  const sequences = records.map((record) => record.sequence);
  const consecutive = sequences.every((sequence, index) => index === 0 || sequence === sequences[index - 1] + 1);
  const countsValid =
    isSafeCount(updates.epoch) &&
    (updates.oldestSequence === undefined || isSafeCount(updates.oldestSequence)) &&
    (updates.nextSequence === undefined || isSafeCount(updates.nextSequence)) &&
    records.every(
      (record) =>
        Number.isSafeInteger(record.sequence) &&
        record.sequence >= 1 &&
        Number.isSafeInteger(record.wireSize) &&
        record.wireSize >= 1 &&
        record.wireSize <= MAX_RECORD_WIRE_BYTES,
    );
  const wireBytes = records.reduce((sum, record) => sum + record.wireSize, 0);
  if (!consecutive || !countsValid || records.length > MAX_RUN_LOG_LINES || wireBytes > MAX_RUN_LOG_WIRE_BYTES) {
    return undefined;
  }
  const lines: RunLogLineView[] = [];
  for (const record of records) {
    const text = recordLineText(record);
    if (text !== undefined) {
      lines.push({ sequence: record.sequence, text, wireSize: record.wireSize });
    }
  }
  return { records, sequences, lines };
}

/** v1（記録の窓）の追記分を適用する。行・位置・省略注記は、応答が確定できたときに
 * 一括で置き換えます。検査を通らない応答は捨てて位置なしで取り直します。
 * 末尾未確認の間は確認済みの行と位置を保ちます。 */
export function applyRecordUpdates(view: RunLogView, updates: RunUpdates): RunLogView {
  if (view.recordVersion === 0 && view.v1SwitchPending !== true) {
    // v0 で確定した表示への v1 の応答は、版が合わないため採用しません。活動と
    // 鮮度も v0 のものを保ちます。logsRemoved だけは先に扱います。確定した版は
    // v0 のまま、位置だけを落として v1 への切替待ちにし、次の取得は位置なしの
    // v1 にします（上流が v1 へ戻った場合の再交渉）。
    return {
      ...view,
      lines: updates.logsRemoved ? [] : view.lines,
      cursor: undefined,
      logsRemoved: updates.logsRemoved,
      v1SwitchPending: true,
      v1Probe: false,
      v0Polls: undefined,
    };
  }
  const waitingForV1 = view.recordVersion === 0;
  if (waitingForV1 && updates.logsRemoved) {
    // 切替待ちでも logsRemoved だけは先に採用し、確定した版と活動は保ちます。
    return { ...view, lines: [], cursor: undefined, logsRemoved: true };
  }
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
      versionSwitchPending: false,
      v1SwitchPending: false,
      v1Probe: false,
    };
  }
  if (updates.tailUnconfirmed === true) {
    if (waitingForV1) {
      // 切替待ちでは末尾未確認で版・活動・鮮度を確定しません。
      return view;
    }
    return {
      ...view,
      activity: updates.activity,
      logsRemoved: updates.logsRemoved,
      recordVersion: 1,
      tailUnconfirmed: true,
      versionProbe: false,
      versionSwitchPending: false,
    };
  }
  const prepared = prepareRecords(updates);
  if (prepared === undefined) {
    if (waitingForV1) {
      return view;
    }
    return refetchWithoutCursor(view, updates);
  }
  if (updates.reset) {
    return applyRecordReset(view, updates, prepared);
  }
  if (waitingForV1) {
    // 切替待ちでは差分で v1 を確定しません。正規の reset を待ちます。
    return view;
  }
  return applyRecordDiff(view, updates, prepared);
}

/** v1 の reset を適用する。非空の reset は最古と末尾の両方を持ち、件数がその範囲と
 * 一致しなければ採用しません。空の reset は末尾が0（または省略）で最古が1（または
 * 省略）のときだけ確定し、食い違うなら表示と省略注記を保って位置なしで取り直します。 */
function applyRecordReset(view: RunLogView, updates: RunUpdates, prepared: PreparedRecords): RunLogView {
  const { records, sequences } = prepared;
  // v1 への切替待ちで不正な reset を受けたら、活動を含む確定した状態をすべて
  // 保ちます。通常の v1 では、表示と省略注記を保って位置なしで取り直します。
  const reject = (): RunLogView => (view.recordVersion === 0 ? view : refetchWithoutCursor(view, updates));
  if (records.length > 0) {
    if (updates.oldestSequence === undefined || updates.nextSequence === undefined) {
      return reject();
    }
    if (sequences[0] !== updates.oldestSequence || sequences.at(-1) !== updates.nextSequence) {
      return reject();
    }
    if (records.length !== updates.nextSequence - updates.oldestSequence + 1) {
      return reject();
    }
  } else if (updates.nextSequence !== undefined && updates.nextSequence !== 0) {
    return reject();
  } else if (updates.oldestSequence !== undefined && updates.oldestSequence !== 1) {
    // 空窓の最古は1です。食い違う最古を持つ空の reset は確定しません。
    return reject();
  }
  // 空の reset では省略された nextSequence を 0 として、新しい世代の空窓を確定します。
  const next = updates.nextSequence ?? sequences.at(-1) ?? 0;
  return {
    ...view,
    lines: prepared.lines,
    recordWindow: records.map((record) => ({ sequence: record.sequence, wireSize: record.wireSize })),
    cursor: { epoch: updates.epoch, sequence: next },
    activity: updates.activity,
    logsRemoved: updates.logsRemoved,
    recordVersion: 1,
    lastSuccessAt: updates.lastSuccessAt ?? view.lastSuccessAt,
    tailUnconfirmed: false,
    historyOmitted: updates.historyOmitted ?? false,
    versionProbe: false,
    versionSwitchPending: false,
    v1SwitchPending: false,
    v1Probe: false,
  };
}

/** v1 の差分を適用する。位置を飛ばす差分と、次の位置が無い・最後の記録と合わない
 * 非空の差分は採用しません。保持位置が上流の最古より前（最古−1 より前）を指す
 * 差分は、続きが欠けるため確定せず位置なしで取り直します。足した結果も、全記録
 * （表示しない記録も含みます）で数えた件数と累積の大きさの上限へ先頭から落として
 * 連続した末尾へ絞り、画面の行はその確定した窓から選びます。落とした場合は省略
 * 注記を立てます。上流の最古が進んでも、確認済みの行は上限の絞り以外では
 * 落としません。 */
function applyRecordDiff(view: RunLogView, updates: RunUpdates, prepared: PreparedRecords): RunLogView {
  const { records, sequences } = prepared;
  const cursor = view.cursor;
  if (cursor === undefined || cursor.epoch !== updates.epoch) {
    return refetchWithoutCursor(view, updates);
  }
  if (updates.oldestSequence !== undefined && cursor.sequence < updates.oldestSequence - 1) {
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
  // 窓の算定は全記録で行います。窓の保持が無い状態（復元した表示など）では、
  // 表示行の番号と大きさから窓を組み直します。
  const previousWindow =
    view.recordWindow ??
    view.lines.flatMap((line) =>
      line.sequence === undefined ? [] : [{ sequence: line.sequence, wireSize: line.wireSize ?? 0 }],
    );
  let window = [...previousWindow, ...records.map((record) => ({ sequence: record.sequence, wireSize: record.wireSize }))];
  let windowBytes = window.reduce((sum, entry) => sum + entry.wireSize, 0);
  let dropped = false;
  while (window.length > MAX_RUN_LOG_LINES || windowBytes > MAX_RUN_LOG_WIRE_BYTES) {
    const head = window[0];
    if (head === undefined) {
      break;
    }
    windowBytes -= head.wireSize;
    window = window.slice(1);
    dropped = true;
  }
  const windowStart = window[0]?.sequence;
  const lines = [...view.lines, ...prepared.lines].filter(
    (line) => line.sequence === undefined || windowStart === undefined || line.sequence >= windowStart,
  );
  return {
    ...view,
    lines,
    recordWindow: window,
    cursor: { epoch: updates.epoch, sequence: next },
    activity: updates.activity,
    logsRemoved: updates.logsRemoved,
    recordVersion: 1,
    lastSuccessAt: updates.lastSuccessAt ?? view.lastSuccessAt,
    tailUnconfirmed: false,
    historyOmitted: dropped || (updates.historyOmitted ?? view.historyOmitted),
    versionProbe: false,
    versionSwitchPending: false,
    v1SwitchPending: false,
    v1Probe: false,
  };
}
