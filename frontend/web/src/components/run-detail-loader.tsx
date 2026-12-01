import type { ReactElement } from "react";
import { notFound } from "next/navigation";
import {
  BackendUnavailableError,
  backendUnavailableSituation,
  getBackendClient,
  RunNotFoundError,
} from "../grpc/client";
import type { GetRunDetailResponse } from "../proto/taktdash";
import { createLastLoaded } from "../state/last-loaded";
import { BackendUnavailableOver } from "./backend-unavailable-notice";
import { loadServerState } from "../state/server-state";
import { RunDetailContent } from "./run-detail-content";

type RunDetailLoaderProps = {
  params: Promise<{ slug: string }>;
};

type LoadResult =
  | { kind: "found"; detail: GetRunDetailResponse }
  | { kind: "unavailable"; error: BackendUnavailableError };

// run が見つからないときは 404 を返す（order.md:27）。gRPC の NOT_FOUND と
// 応答の runSlug 不一致は、どちらも RunNotFoundError として扱う。backend 自体に
// 接続できないときはページを落とさず、接続できない旨を表示する（order.md:21）。
// 前に読めた run なら、見出しと内容を残してその上に通知を出す（issue #309）。
const lastRunDetails = createLastLoaded<GetRunDetailResponse>();

// 控えを出してよい世代か確かめる。いまの概要が同じプロジェクトを同じ所属サーバー・
// 同じ所属世代（fileHost）で示しているときだけ、前に読めた詳細を出す。サーバーや
// 所属世代が切り替わっていたら、旧世代の控えを再表示しない（issue #281 設計書 §3.3）。
// 概要を読めず世代を確認できないときは、issue #309 のとおり控えを残す。
const canRestore = async (detail: GetRunDetailResponse): Promise<boolean> => {
  let loaded;
  try {
    loaded = await loadServerState();
  } catch {
    return true;
  }
  if (!loaded.snapshotLoaded) {
    return true;
  }
  const project = loaded.state.projects.find((entry) => entry.name === detail.project);
  if (project === undefined || project.serverId !== detail.serverId) {
    return false;
  }
  return (project.fileHost ?? "") === (detail.fileHost ?? "");
};

export async function RunDetailLoader({ params }: RunDetailLoaderProps): Promise<ReactElement> {
  const { slug } = await params;
  let result: LoadResult;
  try {
    result = { kind: "found", detail: await getBackendClient().getRunDetail(slug) };
  } catch (error) {
    if (error instanceof RunNotFoundError) {
      notFound();
    }
    if (error instanceof BackendUnavailableError) {
      result = { kind: "unavailable", error };
    } else {
      throw error;
    }
  }
  if (result.kind === "unavailable") {
    const isUnsupported = result.error.failureClass?.startsWith("run-files-unsupported-") === true;
    if (isUnsupported) {
      // 未対応の所属へ移った時点で旧世代の控えを破棄し、後続の一時通信断＋概要取得失敗でも
      // 旧 Local 詳細が復活しないようにする（issue #281 設計書 §3.3）。
      lastRunDetails.forget(slug);
    }
    const last = isUnsupported ? undefined : lastRunDetails.recall(slug);
    const restore = last !== undefined && (await canRestore(last)) ? last : undefined;
    return (
      <BackendUnavailableOver situation={backendUnavailableSituation(result.error)}>
        {restore === undefined ? null : <RunDetailContent detail={restore} now={new Date()} />}
      </BackendUnavailableOver>
    );
  }
  // 公開射影の保証が無い詳細は控えに残さない（issue #80 A1）。切断後の表示へ元の文面が
  // 残らないようにするためです。
  if (result.detail.publicProjectionVersion === 1) {
    lastRunDetails.remember(slug, result.detail);
  }
  let serverName: string | undefined;
  try {
    const loaded = await loadServerState();
    serverName = loaded.state.servers.find((server) => server.serverId === result.detail.serverId)?.name;
  } catch {
    serverName = undefined;
  }
  return (
    <BackendUnavailableOver>
      <RunDetailContent detail={result.detail} now={new Date()} serverName={serverName} />
    </BackendUnavailableOver>
  );
}
