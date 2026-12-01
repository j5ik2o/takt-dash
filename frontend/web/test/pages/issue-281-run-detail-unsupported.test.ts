// issue #281 フェーズ 1 RED テスト（重4a・重4c の Web 側）。
//
// 1. 重4(a): 非 Local 所属での未対応応答（gRPC UNIMPLEMENTED + x-takt-dash-failure）を
//    RunDetailLoader が Remote / Unknown の固定 2 文言で表示し、404 や接続不能へ化けさせないこと。
// 2. 重4(c): 所属・サーバー世代が切り替わった後の一時失敗や未対応応答で、
//    RunDetailLoader が旧世代の控え（lastRunDetails）を再表示しないこと。
import test from "node:test";
import assert from "node:assert/strict";
import { Children, isValidElement, type ReactElement, type ReactNode } from "react";
import * as grpc from "@grpc/grpc-js";
import { renderToStaticMarkup } from "react-dom/server";
import { createDashboardState, createRunDetailResponse } from "../support/fixtures.ts";
import { startTaktDashServer, type ServerBehavior } from "../support/grpc-server.ts";
import { closeBackendClient } from "../../src/grpc/client.ts";
import { LiveRunLog } from "../../src/components/live-run-log.tsx";
import { RunDetailContent } from "../../src/components/run-detail-content.tsx";
import { RunDetailLoader } from "../../src/components/run-detail-loader.tsx";

const withServerEnv = async <T>(address: string, run: () => Promise<T>): Promise<T> => {
  await closeBackendClient();
  const previous = process.env.TAKTDASH_BACKEND_ADDR;
  process.env.TAKTDASH_BACKEND_ADDR = address;
  try {
    return await run();
  } finally {
    await closeBackendClient();
    if (previous === undefined) {
      delete process.env.TAKTDASH_BACKEND_ADDR;
    } else {
      process.env.TAKTDASH_BACKEND_ADDR = previous;
    }
  }
};

const renderRunDetail = async (slug: string): Promise<string> => {
  const element = await RunDetailLoader({ params: Promise.resolve({ slug }) });
  return renderToStaticMarkup(element);
};

test("重4a: Remote 未対応の UNIMPLEMENTED を固定文言で表示する", async () => {
  const metadata = new grpc.Metadata();
  metadata.set("x-takt-dash-failure", "run-files-unsupported-remote");
  const server = await startTaktDashServer({
    runDetail: { code: grpc.status.UNIMPLEMENTED, details: "remote unsupported", metadata },
  });
  try {
    const html = await withServerEnv(server.address, () => renderRunDetail("red-4a-remote"));
    assert.ok(
      html.includes("接続先のプロジェクトの run ログは、まだ読めません"),
      `Remote 未対応文言が表示されること: ${html}`,
    );
  } finally {
    await server.shutdown();
  }
});

test("重4a: Unknown 未対応の UNIMPLEMENTED を固定文言で表示する", async () => {
  const metadata = new grpc.Metadata();
  metadata.set("x-takt-dash-failure", "run-files-unsupported-unknown");
  const server = await startTaktDashServer({
    runDetail: { code: grpc.status.UNIMPLEMENTED, details: "unknown unsupported", metadata },
  });
  try {
    const html = await withServerEnv(server.address, () => renderRunDetail("red-4a-unknown"));
    assert.ok(
      html.includes("プロジェクトの所属が未設定のため、run ログはまだ読めません"),
      `Unknown 未対応文言が表示されること: ${html}`,
    );
  } finally {
    await server.shutdown();
  }
});

test("重4c: プロジェクトの所属サーバーが切り替わった後の取得失敗で旧世代の控えを再表示しない", async () => {
  const slug = "red-4c-host-switch";
  const localOverview = createDashboardState();
  const localDetail = createRunDetailResponse(slug);
  localDetail.serverId = localOverview.projects[0].serverId;
  localDetail.project = localOverview.projects[0].name;
  localDetail.workflow = "local-generation-only-workflow";
  localDetail.publicProjectionVersion = 1;

  const behavior: ServerBehavior = {
    overview: localOverview,
    runDetail: localDetail,
  };
  const server = await startTaktDashServer(behavior);
  try {
    await withServerEnv(server.address, async () => {
      const initial = await renderRunDetail(slug);
      assert.ok(initial.includes("local-generation-only-workflow"), "初回は Local 世代の詳細を表示する");

      // 同じプロジェクトの所属サーバーを別サーバーへ切り替え、GetRunDetail を一時失敗させる。
      const switchedOverview = createDashboardState();
      switchedOverview.projects[0].serverId = "mac-studio";
      behavior.overview = switchedOverview;
      behavior.runDetail = { code: grpc.status.UNAVAILABLE, details: "upstream down after switch" };

      const afterSwitch = await renderRunDetail(slug);
      assert.ok(
        !afterSwitch.includes("local-generation-only-workflow"),
        "所属サーバーが切り替わった後の失敗では旧世代の控えを再表示しないこと",
      );
    });
  } finally {
    await server.shutdown();
  }
});

const findLiveRunLog = (node: ReactNode): ReactElement | undefined => {
  if (!isValidElement(node)) {
    return undefined;
  }
  if (node.type === LiveRunLog) {
    return node;
  }
  const props = node.props as { children?: ReactNode };
  for (const child of Children.toArray(props.children)) {
    const found = findLiveRunLog(child);
    if (found !== undefined) {
      return found;
    }
  }
  return undefined;
};

test("Bugbot #2: 同一 serverId のまま fileHost のみ Local → Remote/Unknown へ変わった場合に旧控えを破棄し LiveRunLog の key が変わる", async () => {
  const slug = "red-bugbot2-same-server-filehost-switch";
  const localOverview = createDashboardState();
  localOverview.projects[0].fileHost = "local";
  const localDetail = createRunDetailResponse(slug);
  localDetail.serverId = localOverview.projects[0].serverId;
  localDetail.project = localOverview.projects[0].name;
  localDetail.fileHost = "local";
  localDetail.workflow = "same-server-local-only-workflow";
  localDetail.publicProjectionVersion = 1;

  // LiveRunLog の key が同一 serverId でも fileHost の変化で切り替わること。
  const remoteDetail = { ...localDetail, fileHost: "remote:mac-studio" };
  const unknownDetail = { ...localDetail, fileHost: "unknown" };
  const localLog = findLiveRunLog(RunDetailContent({ detail: localDetail, now: new Date() }));
  const remoteLog = findLiveRunLog(RunDetailContent({ detail: remoteDetail, now: new Date() }));
  const unknownLog = findLiveRunLog(RunDetailContent({ detail: unknownDetail, now: new Date() }));
  assert.ok(localLog !== undefined && remoteLog !== undefined && unknownLog !== undefined, "LiveRunLog が描画されること");
  assert.notEqual(localLog.key, remoteLog.key, "Local → Remote で LiveRunLog の key が変わること");
  assert.notEqual(localLog.key, unknownLog.key, "Local → Unknown で LiveRunLog の key が変わること");

  const behavior: ServerBehavior = {
    overview: localOverview,
    runDetail: localDetail,
  };
  const server = await startTaktDashServer(behavior);
  try {
    await withServerEnv(server.address, async () => {
      const initial = await renderRunDetail(slug);
      assert.ok(initial.includes("same-server-local-only-workflow"), "初回は Local 世代の詳細を表示する");

      // 同一 serverId のまま fileHost だけを remote:mac-studio へ変更して GetRunDetail を一時失敗させる。
      const remoteOverview = createDashboardState();
      remoteOverview.projects[0].serverId = localOverview.projects[0].serverId;
      remoteOverview.projects[0].fileHost = "remote:mac-studio";
      behavior.overview = remoteOverview;
      behavior.runDetail = { code: grpc.status.UNAVAILABLE, details: "upstream down after fileHost change" };

      const afterSwitch = await renderRunDetail(slug);
      assert.ok(
        !afterSwitch.includes("same-server-local-only-workflow"),
        "同一 serverId でも fileHost が変わった後の失敗では旧世代の控えを再表示しないこと",
      );
    });
  } finally {
    await server.shutdown();
  }
});

test("CodeRabbit #5: unsupported 応答で旧控えを破棄し、後続の通信断＋概要取得失敗でも復元しない", async () => {
  const slug = "red-coderabbit5-forget-on-unsupported";
  const localOverview = createDashboardState();
  localOverview.projects[0].fileHost = "local";
  const localDetail = createRunDetailResponse(slug);
  localDetail.serverId = localOverview.projects[0].serverId;
  localDetail.project = localOverview.projects[0].name;
  localDetail.fileHost = "local";
  localDetail.workflow = "forget-on-unsupported-local-workflow";
  localDetail.publicProjectionVersion = 1;

  const behavior: ServerBehavior = {
    overview: localOverview,
    runDetail: localDetail,
  };
  const server = await startTaktDashServer(behavior);
  try {
    await withServerEnv(server.address, async () => {
      const initial = await renderRunDetail(slug);
      assert.ok(initial.includes("forget-on-unsupported-local-workflow"), "初回は Local 詳細を表示する");

      // 1) UNIMPLEMENTED (run-files-unsupported-remote) を受けた時点で旧控えを破棄する。
      const metadata = new grpc.Metadata();
      metadata.set("x-takt-dash-failure", "run-files-unsupported-remote");
      behavior.runDetail = { code: grpc.status.UNIMPLEMENTED, details: "remote unsupported", metadata };
      const unsupportedHtml = await renderRunDetail(slug);
      assert.ok(unsupportedHtml.includes("接続先のプロジェクトの run ログは、まだ読めません"));
      assert.ok(!unsupportedHtml.includes("forget-on-unsupported-local-workflow"));

      // 2) 後続で GetRunDetail・GetOverview ともに UNAVAILABLE になっても旧 Local 控えは復活しない。
      behavior.overview = { code: grpc.status.UNAVAILABLE, details: "overview unavailable" };
      behavior.runDetail = { code: grpc.status.UNAVAILABLE, details: "detail unavailable" };
      const afterUnavailable = await renderRunDetail(slug);
      assert.ok(
        !afterUnavailable.includes("forget-on-unsupported-local-workflow"),
        "unsupported 応答で破棄した旧控えは、後続の通信断＋概要取得失敗でも復元しないこと",
      );
    });
  } finally {
    await server.shutdown();
  }
});
