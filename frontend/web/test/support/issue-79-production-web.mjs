import { once } from "node:events";
import { createServer } from "node:http";
import { fileURLToPath } from "node:url";
import next from "next";

const host = "127.0.0.1";
export const webDirectory = fileURLToPath(new URL("../../", import.meta.url));

export async function startProductionWeb(intercept = () => false) {
  const server = createServer();
  const listening = once(server, "listening");
  server.listen(0, host);
  await listening;
  const { port } = server.address();
  let app;
  const close = async () => {
    server.closeAllConnections();
    await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
    await app?.close();
  };
  try {
    app = next({ dev: false, dir: webDirectory, hostname: host, port, httpServer: server });
    await app.prepare();
    const handle = app.getRequestHandler();
    server.on("request", (request, response) => {
      if (!intercept(request, response)) void handle(request, response);
    });
    return { origin: "http://" + host + ":" + port, close };
  } catch (error) {
    await close();
    throw error;
  }
}
