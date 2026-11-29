import { createServer, type Server } from "node:http";
import { expect, test } from "@playwright/test";
import { startStack } from "../support/stack";

// issue #479：e2e のスタックは、取った番号を web の起動までの間に他のプロセスに取られると
// listen EADDRINUSE で起動に失敗していた。web に渡す番号を起動の直前に別のソケットで塞ぎ、
// スタックが番号を取り直して起動できることを確かめる。

// web と同じ 0.0.0.0 で待ち受けて番号を塞ぐ。127.0.0.1 で塞ぐと、macOS では web が 0.0.0.0 へ
// 重ねて bind できてしまい、取り合いを再現できない。塞ぐ側は HTTP 200 を返し、
// スタックがその応答を web の起動と取り違えないことも確かめる。
const occupy = (port: number): Promise<Server> =>
  new Promise((resolve, reject) => {
    const server = createServer((_request, response) => response.end("blocker"));
    server.once("error", reject);
    server.listen(port, "0.0.0.0", () => resolve(server));
  });

test("web に渡す番号を先に塞がれても、番号を取り直して起動する", async () => {
  const blockers: Server[] = [];
  const offered: number[] = [];
  try {
    const stack = await startStack({
      beforeWebStart: async (port) => {
        offered.push(port);
        if (blockers.length === 0) {
          blockers.push(await occupy(port));
        }
      },
    });
    try {
      const webPort = Number(new URL(stack.webUrl).port);
      expect(offered.length).toBeGreaterThanOrEqual(2);
      expect(webPort).not.toBe(offered[0]);
      expect(webPort).toBe(offered[offered.length - 1]);
      const response = await fetch(stack.webUrl);
      expect(response.ok).toBe(true);
      expect(await response.text()).not.toBe("blocker");
    } finally {
      await stack.stop();
    }
  } finally {
    await Promise.all(
      blockers.map((server) => {
        server.closeAllConnections();
        return new Promise<void>((resolve) => server.close(() => resolve()));
      }),
    );
  }
});
