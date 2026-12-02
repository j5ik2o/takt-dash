// 判断待ちの操作を受け付ける Route Handler の契約。
//
// ブラウザは backend の gRPC を直接呼ばない。Route Handler が入力を検証し、
// 受け取った値をそのまま gRPC の書き込み API へ渡す。ここではダミー gRPC サーバーが
// 実際に受け取ったリクエストを観測する。
import test from "node:test";
import assert from "node:assert/strict";
import * as grpc from "@grpc/grpc-js";
import { NextRequest } from "next/server";
import { reserveClosedAddress, startTaktDashServer, type RunningServer } from "../support/grpc-server.ts";
import { POST as postAnswer } from "../../app/api/decisions/answer/route.ts";
import { POST as postWithdraw } from "../../app/api/decisions/withdraw/route.ts";
import { POST as postMerge } from "../../app/api/decisions/merge/route.ts";
import { POST as postApproveRegistration } from "../../app/api/decisions/goal-registration/approve/route.ts";
import { POST as postRejectRegistration } from "../../app/api/decisions/goal-registration/reject/route.ts";
import { closeBackendClient } from "../../src/grpc/client.ts";

type RouteHandler = (request: NextRequest) => Promise<Response>;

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

const postWithHeaders = (
  handler: RouteHandler,
  path: string,
  body: unknown,
  headers: Record<string, string>,
): Promise<Response> =>
  handler(
    new NextRequest(`http://localhost${path}`, {
      method: "POST",
      headers,
      body: JSON.stringify(body),
    }),
  );

// 画面（ブラウザ）からの正規の書き込みと同じ形。許可ホストの Host と、それに一致する Origin を付ける。
// Origin の無い要求は境界で拒否されるため、入力や backend の応答を確かめるテストはこの形で送る。
const SAME_ORIGIN_HEADERS = { host: "localhost:3000", origin: "http://localhost:3000" } as const;

const postJson = (handler: RouteHandler, path: string, body: unknown): Promise<Response> =>
  postWithHeaders(handler, path, body, { "content-type": "application/json", ...SAME_ORIGIN_HEADERS });

const withServer = async (
  behavior: Parameters<typeof startTaktDashServer>[0],
  run: (server: RunningServer) => Promise<void>,
): Promise<void> => {
  const server = await startTaktDashServer(behavior);
  try {
    await withServerEnv(server.address, () => run(server));
  } finally {
    await server.shutdown();
  }
};

const ANSWER_PATH = "/api/decisions/answer";
const MERGE_PATH = "/api/decisions/merge";
const APPROVE_PATH = "/api/decisions/goal-registration/approve";
const REJECT_PATH = "/api/decisions/goal-registration/reject";

type AnswerRequest = {
  serverId: string;
  project: string;
  goalId?: string;
  inquiryId: string;
  text?: string;
  report?: number;
};

type MergeRequest = {
  serverId: string;
  project: string;
  goalId: string;
  prNumber: number;
  until: string;
};

type RegistrationRequest = {
  serverId: string;
  project: string;
  revision: number;
};

test("回答（自由記述）は text だけを gRPC の AnswerInquiry へ渡す", async () => {
  await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
    const response = await postJson(postAnswer, ANSWER_PATH, {
      serverId: "mini",
      project: "esa",
      goalId: "goal-2",
      inquiryId: "inquiry-text",
      text: " 補足します ",
    });

    assert.equal(response.status, 200);
    assert.equal((await response.json()).ok, true);
    assert.equal(server.requests.length, 1);
    const call = server.requests[0]!;
    assert.equal(call.method, "answerInquiry");
    const request = call.request as AnswerRequest;
    assert.equal(request.serverId, "mini");
    assert.equal(request.project, "esa");
    assert.equal(request.goalId, "goal-2");
    assert.equal(request.inquiryId, "inquiry-text");
    assert.equal(request.text, "補足します");
    assert.equal(request.report, undefined);
  });
});

test("問い合わせの取り下げはゴールあり・なしの両方を gRPC の WithdrawInquiry へ渡す", async () => {
  await withServer({ withdrawInquiry: { inquiryId: "inquiry-standalone" } }, async (server) => {
    const response = await postJson(postWithdraw, "/api/decisions/withdraw", {
      serverId: "mini",
      project: "fraktor-ng-rs",
      inquiryId: "inquiry-standalone",
      reason: " 不要になりました ",
    });

    assert.equal(response.status, 200);
    assert.equal((await response.json()).ok, true);
    assert.equal(server.requests.length, 1);
    const call = server.requests[0]!;
    assert.equal(call.method, "withdrawInquiry");
    const request = call.request as {
      serverId: string;
      project: string;
      goalId?: string;
      inquiryId: string;
      reason?: string;
    };
    assert.equal(request.serverId, "mini");
    assert.equal(request.project, "fraktor-ng-rs");
    assert.equal(request.goalId, undefined);
    assert.equal(request.inquiryId, "inquiry-standalone");
    assert.equal(request.reason, "不要になりました");
  });

  await withServer({ withdrawInquiry: { inquiryId: "inquiry-goal" } }, async (server) => {
    const response = await postJson(postWithdraw, "/api/decisions/withdraw", {
      serverId: "mini",
      project: "takt",
      goalId: "goal-1",
      inquiryId: "inquiry-goal",
    });

    assert.equal(response.status, 200);
    const request = server.requests[0]!.request as { goalId?: string; reason?: string };
    assert.equal(request.goalId, "goal-1");
    assert.equal(request.reason, undefined);
  });
});

test("取り下げで inquiryId 欠落や非文字列の reason は 400 で gRPC を呼ばない", async () => {
  await withServer({ withdrawInquiry: { inquiryId: "inquiry-standalone" } }, async (server) => {
    const missingId = await postJson(postWithdraw, "/api/decisions/withdraw", {
      serverId: "mini",
      project: "esa",
    });
    assert.equal(missingId.status, 400);

    const invalidReason = await postJson(postWithdraw, "/api/decisions/withdraw", {
      serverId: "mini",
      project: "esa",
      inquiryId: "inquiry-1",
      reason: 123,
    });
    assert.equal(invalidReason.status, 400);
    assert.equal(server.requests.length, 0);
  });
});

test("回答（作業の依頼）は report だけを gRPC の AnswerInquiry へ渡す", async () => {
  await withServer({ answerInquiry: { inquiryId: "inquiry-operation" } }, async (server) => {
    const response = await postJson(postAnswer, ANSWER_PATH, {
      serverId: "mini",
      project: "esa",
      goalId: "goal-2",
      inquiryId: "inquiry-operation",
      report: 2,
    });

    assert.equal(response.status, 200);
    const request = server.requests[0]!.request as AnswerRequest;
    assert.equal(request.report, 2);
    assert.equal(request.text, undefined);
  });
});

test("マージ承認は until を merge 固定で gRPC の ApproveGoalMerge へ渡す", async () => {
  await withServer({ approveGoalMerge: { taskName: "マージ", workflow: "simple" } }, async (server) => {
    const response = await postJson(postMerge, MERGE_PATH, {
      serverId: "mini",
      project: "corporate-site",
      goalId: "goal-1",
      prNumber: 418,
    });

    assert.equal(response.status, 200);
    assert.equal((await response.json()).ok, true);
    const call = server.requests[0]!;
    assert.equal(call.method, "approveGoalMerge");
    const request = call.request as MergeRequest;
    assert.equal(request.serverId, "mini");
    assert.equal(request.project, "corporate-site");
    assert.equal(request.goalId, "goal-1");
    assert.equal(request.prNumber, 418);
    assert.equal(request.until, "merge");
  });
});

test("ゴール登録の承認は revision を gRPC の ApproveGoalRegistration へ渡す", async () => {
  await withServer(
    { approveGoalRegistration: { revision: 7, goalId: "goal-new" } },
    async (server) => {
      const response = await postJson(postApproveRegistration, APPROVE_PATH, {
        serverId: "mini",
        project: "takt",
        revision: 7,
      });

      assert.equal(response.status, 200);
      assert.equal((await response.json()).ok, true);
      const call = server.requests[0]!;
      assert.equal(call.method, "approveGoalRegistration");
      const request = call.request as RegistrationRequest;
      assert.equal(request.serverId, "mini");
      assert.equal(request.project, "takt");
      assert.equal(request.revision, 7);
    },
  );
});

test("ゴール登録の却下は revision を gRPC の RejectGoalRegistration へ渡す", async () => {
  await withServer({ rejectGoalRegistration: { revision: 7 } }, async (server) => {
    const response = await postJson(postRejectRegistration, REJECT_PATH, {
      serverId: "mini",
      project: "takt",
      revision: 7,
    });

    assert.equal(response.status, 200);
    assert.equal((await response.json()).ok, true);
    const call = server.requests[0]!;
    assert.equal(call.method, "rejectGoalRegistration");
    const request = call.request as RegistrationRequest;
    assert.equal(request.serverId, "mini");
    assert.equal(request.project, "takt");
    assert.equal(request.revision, 7);
  });
});

test("問い合わせの識別子が無い回答は 400 で gRPC を呼ばない", async () => {
  await withServer({ answerInquiry: { inquiryId: "x" } }, async (server) => {
    const response = await postJson(postAnswer, ANSWER_PATH, {
      serverId: "mini",
      project: "esa",
      goalId: "goal-2",
      text: "回答",
    });

    assert.equal(response.status, 400);
    assert.equal((await response.json()).ok, false);
    assert.equal(server.requests.length, 0);
  });
});

test("text と report を同時に送る回答は 400 で gRPC を呼ばない", async () => {
  await withServer({ answerInquiry: { inquiryId: "x" } }, async (server) => {
    const response = await postJson(postAnswer, ANSWER_PATH, {
      serverId: "mini",
      project: "esa",
      goalId: "goal-2",
      inquiryId: "inquiry-text",
      text: "回答",
      report: 1,
    });

    assert.equal(response.status, 400);
    assert.equal(server.requests.length, 0);
  });
});

test("プルリクエスト番号が正の整数でないマージ承認は 400 で gRPC を呼ばない", async () => {
  await withServer({ approveGoalMerge: { taskName: "マージ", workflow: "simple" } }, async (server) => {
    const response = await postJson(postMerge, MERGE_PATH, {
      serverId: "mini",
      project: "corporate-site",
      goalId: "goal-1",
      prNumber: 0,
    });

    assert.equal(response.status, 400);
    assert.equal(server.requests.length, 0);
  });
});

test("revision が正の整数でないゴール登録の承認は 400 で gRPC を呼ばない", async () => {
  await withServer({ approveGoalRegistration: { revision: 7, goalId: "goal-new" } }, async (server) => {
    const response = await postJson(postApproveRegistration, APPROVE_PATH, {
      serverId: "mini",
      project: "takt",
      revision: 0,
    });

    assert.equal(response.status, 400);
    assert.equal(server.requests.length, 0);
  });
});

test("backend が INVALID_ARGUMENT を返すと 400 と失敗の文言を返す", async () => {
  await withServer(
    {
      answerInquiry: {
        code: grpc.status.INVALID_ARGUMENT,
        details: "問い合わせはゴールに属していません。",
      },
    },
    async () => {
      const response = await postJson(postAnswer, ANSWER_PATH, {
        serverId: "mini",
        project: "esa",
        goalId: "goal-2",
        inquiryId: "inquiry-without-goal",
        text: "回答",
      });

      assert.equal(response.status, 400);
      assert.deepEqual(await response.json(), {
        ok: false,
        error: "問い合わせはゴールに属していません。",
      });
    },
  );
});

test("backend が一覧との食い違いで断ると 409 と backend の理由を返す", async () => {
  await withServer(
    {
      approveGoalRegistration: {
        code: grpc.status.FAILED_PRECONDITION,
        details: "ゴール登録案 revision 2 は、いまの承認待ちにありません。画面を読み込み直してから、もう一度操作してください。",
      },
    },
    async () => {
      const response = await postJson(postApproveRegistration, APPROVE_PATH, {
        serverId: "mini",
        project: "esa",
        revision: 2,
      });

      assert.equal(response.status, 409);
      assert.deepEqual(await response.json(), {
        ok: false,
        error: "ゴール登録案 revision 2 は、いまの承認待ちにありません。画面を読み込み直してから、もう一度操作してください。",
      });
    },
  );
});

test("backend が判断待ちに無い問い合わせを断ると 404 と backend の理由を返す", async () => {
  await withServer(
    {
      answerInquiry: {
        code: grpc.status.NOT_FOUND,
        details: "問い合わせ inquiry-text はサーバー mini のプロジェクト esa にありません。",
      },
    },
    async () => {
      const response = await postJson(postAnswer, ANSWER_PATH, {
        serverId: "mini",
        project: "esa",
        goalId: "goal-2",
        inquiryId: "inquiry-text",
        text: "回答",
      });

      assert.equal(response.status, 404);
      assert.deepEqual(await response.json(), {
        ok: false,
        error: "問い合わせ inquiry-text はサーバー mini のプロジェクト esa にありません。",
      });
    },
  );
});

test("backend が UNAVAILABLE を返すと 502 と backend の理由を返し、接続不能として扱わない", async () => {
  await withServer(
    {
      answerInquiry: {
        code: grpc.status.UNAVAILABLE,
        details: "道具の実行に失敗しました。",
      },
    },
    async () => {
      const response = await postJson(postAnswer, ANSWER_PATH, {
        serverId: "mini",
        project: "esa",
        goalId: "goal-2",
        inquiryId: "inquiry-text",
        text: "回答",
      });

      assert.equal(response.status, 502);
      assert.deepEqual(await response.json(), {
        ok: false,
        error: "道具の実行に失敗しました。",
      });
    },
  );
});

test("backend に接続できないときは 503 を返し、失敗を画面に伝える", async () => {
  const address = await reserveClosedAddress();
  await withServerEnv(address, async () => {
    const response = await postJson(postAnswer, ANSWER_PATH, {
      serverId: "mini",
      project: "esa",
      goalId: "goal-2",
      inquiryId: "inquiry-text",
      text: "回答",
    });

    assert.equal(response.status, 503);
    assert.deepEqual(await response.json(), {
      ok: false,
      error: "backend に接続できません。",
    });
  });
});

const ANSWER_BODY = {
  serverId: "mini",
  project: "esa",
  goalId: "goal-2",
  inquiryId: "inquiry-text",
  text: "回答",
} as const;

const MERGE_BODY = {
  serverId: "mini",
  project: "corporate-site",
  goalId: "goal-1",
  prNumber: 418,
} as const;

const REGISTRATION_BODY = {
  serverId: "mini",
  project: "takt",
  revision: 7,
} as const;

const writeRoutes: Array<
  [string, RouteHandler, string, unknown, Parameters<typeof startTaktDashServer>[0]]
> = [
  ["回答", postAnswer, ANSWER_PATH, ANSWER_BODY, { answerInquiry: { inquiryId: "inquiry-text" } }],
  [
    "マージ承認",
    postMerge,
    MERGE_PATH,
    MERGE_BODY,
    { approveGoalMerge: { taskName: "マージ", workflow: "simple" } },
  ],
  [
    "ゴール登録の承認",
    postApproveRegistration,
    APPROVE_PATH,
    REGISTRATION_BODY,
    { approveGoalRegistration: { revision: 7, goalId: "goal-new" } },
  ],
  [
    "ゴール登録の却下",
    postRejectRegistration,
    REJECT_PATH,
    REGISTRATION_BODY,
    { rejectGoalRegistration: { revision: 7 } },
  ],
];

test("Content-Type が application/json でない書き込みは 415 で gRPC を呼ばない", async () => {
  for (const [label, handler, path, body, behavior] of writeRoutes) {
    await withServer(behavior, async (server) => {
      const response = await postWithHeaders(handler, path, body, {
        "content-type": "text/plain;charset=UTF-8",
      });

      assert.equal(response.status, 415, label);
      assert.equal(server.requests.length, 0, `${label} は gRPC を呼ばない`);
    });
  }
});

test("charset 付きの application/json は既存どおり許可する", async () => {
  await withServer({ approveGoalMerge: { taskName: "マージ", workflow: "simple" } }, async (server) => {
    const response = await postWithHeaders(postMerge, MERGE_PATH, MERGE_BODY, {
      "content-type": "application/json; charset=utf-8",
      ...SAME_ORIGIN_HEADERS,
    });

    assert.equal(response.status, 200);
    assert.equal(server.requests.length, 1);
  });
});

// 本番の Web は `next start -H 0.0.0.0` で待ち受けるため、route handler の request.url は
// http://0.0.0.0:3000 になる。ブラウザが送る Origin・Host とは一致しないことを前提に検証する。
const LISTEN_BASE = "http://0.0.0.0:3000";
const ALLOWED_HOSTS_ENV = "TAKTDASH_ALLOWED_HOSTS";

// 許可ホストの環境変数を設定（undefined なら削除）して実行し、終わったら元へ戻す。
const withAllowedHostsEnv = async <T>(value: string | undefined, run: () => Promise<T>): Promise<T> => {
  const previous = process.env[ALLOWED_HOSTS_ENV];
  if (value === undefined) {
    delete process.env[ALLOWED_HOSTS_ENV];
  } else {
    process.env[ALLOWED_HOSTS_ENV] = value;
  }
  try {
    return await run();
  } finally {
    if (previous === undefined) {
      delete process.env[ALLOWED_HOSTS_ENV];
    } else {
      process.env[ALLOWED_HOSTS_ENV] = previous;
    }
  }
};

const postFromBrowser = (
  handler: RouteHandler,
  path: string,
  body: unknown,
  headers: Record<string, string>,
): Promise<Response> =>
  handler(
    new NextRequest(`${LISTEN_BASE}${path}`, {
      method: "POST",
      headers: { "content-type": "application/json", ...headers },
      body: JSON.stringify(body),
    }),
  );

test("外部オリジンからの書き込みは 403 で gRPC を呼ばない", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    for (const [label, handler, path, body, behavior] of writeRoutes) {
      await withServer(behavior, async (server) => {
        const response = await postFromBrowser(handler, path, body, {
          host: "localhost:3000",
          origin: "https://evil.example",
        });

        assert.equal(response.status, 403, label);
        assert.deepEqual(await response.json(), { ok: false, error: "このオリジンからは操作できません。" });
        assert.equal(server.requests.length, 0, `${label} は gRPC を呼ばない`);
      });
    }
  });
});

test("request.url と異なっても、許可ホストの Host と一致する Origin の書き込みは許可する", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    for (const [label, handler, path, body, behavior] of writeRoutes) {
      await withServer(behavior, async (server) => {
        const response = await postFromBrowser(handler, path, body, {
          host: "100.106.166.1:3000",
          origin: "http://100.106.166.1:3000",
          "sec-fetch-site": "same-origin",
        });

        assert.equal(response.status, 200, label);
        assert.equal(server.requests.length, 1, `${label} は gRPC を呼ぶ`);
      });
    }
  });
});

test("request.url のオリジンと一致するだけで Host と一致しない Origin は 403 にする", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "100.106.166.1:3000",
        origin: LISTEN_BASE,
      });

      assert.equal(response.status, 403);
      assert.equal(server.requests.length, 0);
    });
  });
});

test("Host と Origin の host が違う書き込みは、どちらも許可ホストでも 403 にする", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    for (const [label, handler, path, body, behavior] of writeRoutes) {
      await withServer(behavior, async (server) => {
        const response = await postFromBrowser(handler, path, body, {
          host: "127.0.0.1:3000",
          origin: "http://100.106.166.1:3000",
        });

        assert.equal(response.status, 403, label);
        assert.equal(server.requests.length, 0, `${label} は gRPC を呼ばない`);
      });
    }
  });
});

test("Host と Origin でポートだけが違う書き込みは 403 にする", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "localhost:3000",
        origin: "http://localhost:4000",
      });

      assert.equal(response.status, 403);
      assert.equal(server.requests.length, 0);
    });
  });
});

test("x-forwarded-host だけが Origin と一致しても書き込みは 403 にする", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "0.0.0.0:3000",
        "x-forwarded-host": "100.106.166.1:3000",
        origin: "http://100.106.166.1:3000",
      });

      assert.equal(response.status, 403);
      assert.equal(server.requests.length, 0);
    });
  });
});

test("Host と Origin が一致していれば、x-forwarded-host の値は判定を変えない", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "100.106.166.1:3000",
        "x-forwarded-host": "evil.example",
        origin: "http://100.106.166.1:3000",
      });

      assert.equal(response.status, 200);
      assert.equal(server.requests.length, 1);
    });
  });
});

test("Host と Origin が一致していても、許可ホストに無いホストからの書き込みは 403 にする", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    for (const [label, handler, path, body, behavior] of writeRoutes) {
      await withServer(behavior, async (server) => {
        const response = await postFromBrowser(handler, path, body, {
          host: "attacker.example:3000",
          origin: "http://attacker.example:3000",
        });

        assert.equal(response.status, 403, label);
        assert.equal(server.requests.length, 0, `${label} は gRPC を呼ばない`);
      });
    }
  });
});

test("Origin があって Host ヘッダが無い書き込みは 403 にする", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        origin: "http://localhost:3000",
      });

      assert.equal(response.status, 403);
      assert.equal(server.requests.length, 0);
    });
  });
});

test("環境変数で設定した許可ホストは、前後の空白を除いて照合する", async () => {
  await withAllowedHostsEnv(" taktdash.example:3000 ,127.0.0.1:3000", async () => {
    for (const host of ["taktdash.example:3000", "127.0.0.1:3000"]) {
      await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
        const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
          host,
          origin: `http://${host}`,
        });

        assert.equal(response.status, 200, host);
        assert.equal(server.requests.length, 1, `${host} は gRPC を呼ぶ`);
      });
    }
  });
});

test("環境変数で許可ホストを設定しても、IP アドレスで開いた画面からの書き込みは許可する", async () => {
  await withAllowedHostsEnv("taktdash.example:3000", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "100.106.166.1:3000",
        origin: "http://100.106.166.1:3000",
      });

      assert.equal(response.status, 200);
      assert.equal(server.requests.length, 1);
    });
  });
});

test("許可ホストの環境変数はリクエストのたびに読む", async () => {
  await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
    const send = () =>
      postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "taktdash.example:3000",
        origin: "http://taktdash.example:3000",
      });

    const before = await withAllowedHostsEnv(undefined, send);
    const after = await withAllowedHostsEnv("taktdash.example:3000", send);

    assert.equal(before.status, 403);
    assert.equal(after.status, 200);
    assert.equal(server.requests.length, 1);
  });
});

test("既定ポートを明示した許可ホストは、Host と Origin がポートを省略しても許可する", async () => {
  await withAllowedHostsEnv("dash.example:80", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "dash.example",
        origin: "http://dash.example",
      });

      assert.equal(response.status, 200);
      assert.equal(server.requests.length, 1);
    });
  });
});

test("既定ポートを明示した Host と Origin は、許可ホストがポートを省略していても許可する", async () => {
  await withAllowedHostsEnv("dash.example", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "dash.example:80",
        origin: "http://dash.example:80",
      });

      assert.equal(response.status, 200);
      assert.equal(server.requests.length, 1);
    });
  });
});

test("https の既定ポート 443 を明示した許可ホストは、Host と Origin がポートを省略しても許可する", async () => {
  await withAllowedHostsEnv("taktdash.example:443", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "taktdash.example",
        origin: "https://taktdash.example",
      });

      assert.equal(response.status, 200);
      assert.equal(server.requests.length, 1);
    });
  });
});

test("https の既定ポート 443 を明示した Host と Origin は、許可ホストがポートを省略していても許可する", async () => {
  await withAllowedHostsEnv("taktdash.example", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "taktdash.example:443",
        origin: "https://taktdash.example:443",
      });

      assert.equal(response.status, 200);
      assert.equal(server.requests.length, 1);
    });
  });
});

test("パスや userinfo 等を含む許可ホストの設定値は、既定ポートの明示があっても無効とする", async () => {
  const invalidValues = ["dash.example:80/path", "user@dash.example:80", "dash.example:80?query=1", "dash.example:80#fragment"];
  for (const value of invalidValues) {
    await withAllowedHostsEnv(value, async () => {
      await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
        const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
          host: "dash.example",
          origin: "http://dash.example",
        });

        assert.equal(response.status, 403, value);
        assert.equal(server.requests.length, 0, value);
      });
    });
  }
});

// オーナーが実際に開くホスト。機械の IP やポートが変わっても、許可ホストの設定なしで書き込める。
const LOCALLY_RESOLVED_HOSTS: ReadonlyArray<readonly [label: string, host: string]> = [
  ["LAN の IP（いまの en0）", "10.0.1.42:3000"],
  ["LAN の IP（以前の値）", "10.0.1.143:3000"],
  ["VPN 経由で見える私設アドレス", "192.168.30.1:3000"],
  ["Tailscale の IP", "100.106.166.1:3000"],
  ["mDNS の名前（.local）", "j5ik2o-mac-mini.local:3000"],
  ["ルータが配る名前（.lan）", "j5ik2o-mac-mini.lan:3000"],
  ["ドットの無い名前", "j5ik2o-mac-mini:3000"],
  ["ループバックの IP", "127.0.0.1:3000"],
  ["localhost", "localhost:3000"],
  ["IPv6 のループバック", "[::1]:3000"],
  ["3000 以外のポート", "10.0.1.42:53580"],
  ["大文字を含む名前", "J5ik2o-Mac-Mini.local:3000"],
  ["末尾にドットを付けた私設の名前", "j5ik2o-mac-mini.local.:3000"],
  ["末尾にドットを付けた localhost", "localhost.:3000"],
];

test("環境変数が未設定でも、IP アドレスや私設の名前で開いた画面からの書き込みを4本とも許可する", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    for (const [hostLabel, host] of LOCALLY_RESOLVED_HOSTS) {
      for (const [label, handler, path, body, behavior] of writeRoutes) {
        await withServer(behavior, async (server) => {
          const response = await postFromBrowser(handler, path, body, {
            host,
            origin: `http://${host}`,
            "sec-fetch-site": "same-origin",
          });

          assert.equal(response.status, 200, `${hostLabel}: ${label}`);
          assert.equal(server.requests.length, 1, `${hostLabel}: ${label} は gRPC を呼ぶ`);
        });
      }
    }
  });
});

test("私設の名前で開いていても、Origin が Host と違う書き込みは 403 にする", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    for (const [hostLabel, host] of LOCALLY_RESOLVED_HOSTS) {
      await withServer({ approveGoalMerge: { taskName: "マージ", workflow: "simple" } }, async (server) => {
        const response = await postFromBrowser(postMerge, MERGE_PATH, MERGE_BODY, {
          host,
          origin: "http://evil.example:3000",
        });

        assert.equal(response.status, 403, hostLabel);
        assert.equal(server.requests.length, 0, `${hostLabel} は gRPC を呼ばない`);
      });
    }
  });
});

// DNS リバインディング: 攻撃者の公開の名前を利用者の機械へ向け直すと、Host と Origin が
// その名前でそろう。公開の DNS で引ける名前は、設定で許可しない限り拒否する。
test("公開の DNS で引ける名前は、Host と Origin が一致していても、設定で許可しない限り 403 にする", async () => {
  const publicNames = [
    "evil.example:3000",
    "10.0.1.42.evil.example:3000",
    "j5ik2o-mac-mini.local.evil.example:3000",
    "localhost.evil.example:3000",
    "evil.example.:3000",
    "j5ik2o-mac-mini.local.evil.example.:3000",
    "evil.example..:3000",
    "rebind.ts.net:3000",
  ];
  await withAllowedHostsEnv(undefined, async () => {
    for (const host of publicNames) {
      for (const [label, handler, path, body, behavior] of writeRoutes) {
        await withServer(behavior, async (server) => {
          const response = await postFromBrowser(handler, path, body, {
            host,
            origin: `http://${host}`,
            "sec-fetch-site": "same-origin",
          });

          assert.equal(response.status, 403, `${host}: ${label}`);
          assert.equal(server.requests.length, 0, `${host}: ${label} は gRPC を呼ばない`);
        });
      }
    }
  });
});

// Origin の無い要求（curl など、ブラウザ以外からの直接の要求）は、宛先に関係なく拒否する（#303）。
// 宛先は Host ヘッダで表す。本番と同じく、許可ホストの環境変数は設定しない。
const DESTINATIONS: ReadonlyArray<readonly [label: string, host: string]> = [
  ["LAN の IP 宛て", "10.0.1.42:3000"],
  ["ループバック宛て", "127.0.0.1:3000"],
];

for (const [destination, host] of DESTINATIONS) {
  test(`${destination}: Origin の無い書き込みは 403 で gRPC を呼ばない`, async () => {
    await withAllowedHostsEnv(undefined, async () => {
      for (const [label, handler, path, body, behavior] of writeRoutes) {
        await withServer(behavior, async (server) => {
          const response = await postFromBrowser(handler, path, body, { host });

          assert.equal(response.status, 403, label);
          assert.equal(server.requests.length, 0, `${label} は gRPC を呼ばない`);
        });
      }
    });
  });

  test(`${destination}: 別の Origin からの書き込みは 403 で gRPC を呼ばない`, async () => {
    await withAllowedHostsEnv(undefined, async () => {
      for (const [label, handler, path, body, behavior] of writeRoutes) {
        await withServer(behavior, async (server) => {
          const response = await postFromBrowser(handler, path, body, {
            host,
            origin: "https://evil.example",
          });

          assert.equal(response.status, 403, label);
          assert.equal(server.requests.length, 0, `${label} は gRPC を呼ばない`);
        });
      }
    });
  });

  test(`${destination}: 正しい Origin からの書き込みは許可する`, async () => {
    await withAllowedHostsEnv(undefined, async () => {
      for (const [label, handler, path, body, behavior] of writeRoutes) {
        await withServer(behavior, async (server) => {
          const response = await postFromBrowser(handler, path, body, {
            host,
            origin: `http://${host}`,
          });

          assert.equal(response.status, 200, label);
          assert.equal(server.requests.length, 1, `${label} は gRPC を呼ぶ`);
        });
      }
    });
  });
}

test("Origin が無ければ、ほかのヘッダが正規の要求に見えても 403 で gRPC を呼ばない", async () => {
  const cases: ReadonlyArray<readonly [label: string, headers: Record<string, string>]> = [
    ["Host も無い", {}],
    ["許可ホストに無い Host", { host: "whatever.example" }],
    ["Sec-Fetch-Site: same-origin", { host: "127.0.0.1:3000", "sec-fetch-site": "same-origin" }],
    ["Sec-Fetch-Site: none", { host: "127.0.0.1:3000", "sec-fetch-site": "none" }],
    ["Referer が許可ホスト", { host: "127.0.0.1:3000", referer: "http://127.0.0.1:3000/decisions" }],
    ["x-forwarded-host が許可ホスト", { host: "127.0.0.1:3000", "x-forwarded-host": "127.0.0.1:3000" }],
  ];
  await withAllowedHostsEnv(undefined, async () => {
    for (const [label, headers] of cases) {
      await withServer({ approveGoalMerge: { taskName: "マージ", workflow: "simple" } }, async (server) => {
        const response = await postFromBrowser(postMerge, MERGE_PATH, MERGE_BODY, headers);

        assert.equal(response.status, 403, label);
        assert.equal(server.requests.length, 0, `${label} は gRPC を呼ばない`);
      });
    }
  });
});

test("Origin が null や空の書き込みは 403 で gRPC を呼ばない", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    for (const origin of ["null", ""]) {
      await withServer({ approveGoalMerge: { taskName: "マージ", workflow: "simple" } }, async (server) => {
        const response = await postFromBrowser(postMerge, MERGE_PATH, MERGE_BODY, {
          host: "127.0.0.1:3000",
          origin,
        });

        assert.equal(response.status, 403, JSON.stringify(origin));
        assert.equal(server.requests.length, 0, JSON.stringify(origin));
      });
    }
  });
});

test("Sec-Fetch-Site が cross-site の書き込みは 403 で gRPC を呼ばない", async () => {
  for (const [label, handler, path, body, behavior] of writeRoutes) {
    await withServer(behavior, async (server) => {
      const response = await postWithHeaders(handler, path, body, {
        "content-type": "application/json",
        "sec-fetch-site": "cross-site",
      });

      assert.equal(response.status, 403, label);
      assert.equal(server.requests.length, 0, `${label} は gRPC を呼ばない`);
    });
  }
});

test("Sec-Fetch-Site が cross-site なら、許可ホストの Host と Origin が一致していても 403 にする", async () => {
  await withAllowedHostsEnv(undefined, async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "100.106.166.1:3000",
        origin: "http://100.106.166.1:3000",
        "sec-fetch-site": "cross-site",
      });

      assert.equal(response.status, 403);
      assert.equal(server.requests.length, 0);
    });
  });
});

test("許可ホストが 443 を明示し、Origin が http（既定ポート 80）でも、Host の 443 とは一致扱いにしない", async () => {
  await withAllowedHostsEnv("taktdash.example:443", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "taktdash.example:443",
        origin: "http://taktdash.example",
      });

      assert.equal(response.status, 403);
      assert.equal(server.requests.length, 0);
    });
  });
});

test("許可ホストが 80 を明示し、Origin が https（既定ポート 443）でも、Host の 80 とは一致扱いにしない", async () => {
  await withAllowedHostsEnv("taktdash.example:80", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "taktdash.example:80",
        origin: "https://taktdash.example",
      });

      assert.equal(response.status, 403);
      assert.equal(server.requests.length, 0);
    });
  });
});

test("http の Origin が 443 を明示し、Host と許可ホストも 443 で一致する書き込みは許可する", async () => {
  await withAllowedHostsEnv("taktdash.example:443", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "taktdash.example:443",
        origin: "http://taktdash.example:443",
      });

      assert.equal(response.status, 200);
      assert.equal(server.requests.length, 1);
    });
  });
});

test("https の Origin が 80 を明示し、Host と許可ホストも 80 で一致する書き込みは許可する", async () => {
  await withAllowedHostsEnv("taktdash.example:80", async () => {
    await withServer({ answerInquiry: { inquiryId: "inquiry-text" } }, async (server) => {
      const response = await postFromBrowser(postAnswer, ANSWER_PATH, ANSWER_BODY, {
        host: "taktdash.example:80",
        origin: "https://taktdash.example:80",
      });

      assert.equal(response.status, 200);
      assert.equal(server.requests.length, 1);
    });
  });
});
