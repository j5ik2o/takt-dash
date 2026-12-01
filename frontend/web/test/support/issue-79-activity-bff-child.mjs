import { DatabaseSync } from "node:sqlite";
import { mock } from "node:test";
import { startProductionWeb } from "./issue-79-production-web.mjs";

let web;
process.once("disconnect", () => process.exit(0));
process.on("message", async ({ type, request, now, databasePath }) => {
  try {
    if (type === "start") {
      // 起動先を確認する試験用の読取。製品のスキーマや参照は作成しない。
      new DatabaseSync(databasePath, { readOnly: true }).close();
      web = await startProductionWeb();
      mock.timers.enable({ apis: ["Date"], now });
      process.send({ request, origin: web.origin });
    } else if (type === "clock") {
      mock.timers.setTime(now);
      process.send({ request });
    } else if (type === "close") {
      await web.close();
      process.exit(0);
    }
  } catch {
    process.send?.({ request, failed: true });
  }
});
