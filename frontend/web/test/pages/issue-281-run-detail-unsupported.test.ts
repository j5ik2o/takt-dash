// issue #281 フェーズ 1 RED テスト（重4a・重4c の Web 側）。
//
// 1. 重4(a): 非 Local 所属での未対応応答（gRPC UNIMPLEMENTED + x-takt-dash-failure）を
//    RunDetailLoader が Remote / Unknown の固定 2 文言で表示し、404 や接続不能へ化けさせないこと。
// 2. 重4(c): 所属・サーバー世代が切り替わった後の一時失敗や未対応応答で、
//    RunDetailLoader が旧世代の控え（lastRunDetails）を再表示しないこと。
import test from "node:test";
import assert from "node:assert/strict";
import * as grpc from "@grpc/grpc-js";
import { renderToStaticMarkup } from "react-dom/server";
import { createDashboardState, createRunDetailResponse } from "../support/fixtures.ts";
import { startTaktDashServer, type ServerBehavior } from "../support/grpc-server.ts";
import { closeBackendClient } from "../../src/grpc/client.ts";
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
