// proto/ から生成した TypeScript のクライアントへ型が揃っているかを、型検査で確かめる。
//
// このファイルは `tsc --noEmit`（make done の typecheck）で検査される。生成コードが
// 配線されていない、または proto の型と食い違う状態を、型エラーとして失敗させる。
// 画面と Route Handler は後続のタスクのため、ここでは型の存在と配線だけを観測する。
import {
  type BuildInfo,
  type DashboardState,
  type GetRunDetailRequest,
  type HostLoad,
  HostLoadLevel,
  HostLoadStatus,
  type PendingDecision,
  PendingDecisionType,
} from "./proto/taktdash";

export type ProtoContract = {
  state: DashboardState;
  inquiry: PendingDecision;
  runDetail: GetRunDetailRequest;
  buildInfo: BuildInfo;
  hostLoad: HostLoad;
};

export const hostLoadStatuses: HostLoadStatus[] = [
  HostLoadStatus.HOST_LOAD_STATUS_UNSPECIFIED,
  HostLoadStatus.HOST_LOAD_STATUS_OK,
  HostLoadStatus.HOST_LOAD_STATUS_UNAVAILABLE,
];

export const hostLoadLevels: HostLoadLevel[] = [
  HostLoadLevel.HOST_LOAD_LEVEL_UNSPECIFIED,
  HostLoadLevel.HOST_LOAD_LEVEL_NORMAL,
  HostLoadLevel.HOST_LOAD_LEVEL_HIGH,
];

export const pendingDecisionTypes: PendingDecisionType[] = [
  PendingDecisionType.PENDING_DECISION_TYPE_UNSPECIFIED,
  PendingDecisionType.PENDING_DECISION_TYPE_INQUIRY,
  PendingDecisionType.PENDING_DECISION_TYPE_AWAITING_MERGE,
  PendingDecisionType.PENDING_DECISION_TYPE_GOAL_REGISTRATION,
];
