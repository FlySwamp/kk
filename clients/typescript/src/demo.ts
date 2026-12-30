// Starts what the scenarios need on this machine: an addon, a video server and the real backend.
import { execFileSync, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { runScenarios } from "./scenarios.ts";

// Under 5 MB the backend takes a video for a fake one.
const VIDEO = Buffer.alloc(6_000_000, 1);
const SRT = "1\n00:00:01,000 --> 00:00:04,000\nBonjour.\n";
// Not an IMDb id: the backend then asks no service on the Internet for skippable parts.
const SERIES = "demo:show";

const manifest = {
  id: "demo.addon",
  version: "1.0.0",
  name: "Demo",
  description: "Addon de démonstration",
  types: ["series"],
  idPrefixes: ["demo"],
  resources: ["catalog", "meta", "stream", "subtitles"],
  catalogs: [{ type: "series", id: "top", name: "Séries démo" }],
};
const series = { id: SERIES, type: "series", name: "La série démo" };

function answer(origin: string, request: IncomingMessage, response: ServerResponse): void {
  const path = decodeURIComponent(new URL(request.url ?? "/", origin).pathname);
  const send = (body: unknown) => {
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify(body));
  };
  if (path === "/manifest.json") return send(manifest);
  if (path === "/catalog/series/top.json") return send({ metas: [series] });
  if (path === `/meta/series/${SERIES}.json`) {
    const videos = [1, 2, 3].map((episode) => ({
      id: `${SERIES}:${episode}`,
      season: 1,
      episode,
      title: `Épisode ${episode}`,
      released: `2024-01-0${episode}T00:00:00.000Z`,
    }));
    return send({ meta: { ...series, videos } });
  }
  const stream = /^\/stream\/series\/demo:show:(\d)\.json$/.exec(path);
  if (stream) {
    const streams = ["1080p", "720p"].map((quality) => ({
      name: `Demo ${quality}`,
      url: `${origin}/video/${stream[1]}-${quality}.mkv`,
      behaviorHints: { filename: `Demo.Show.S01E0${stream[1]}.${quality}.WEB-DL.mkv` },
    }));
    return send({ streams });
  }
  if (path.startsWith("/subtitles/")) {
    return send({ subtitles: [{ id: "fr", url: `${origin}/fr.srt`, lang: "fre" }] });
  }
  if (path === "/fr.srt") return void response.end(SRT);
  if (path.startsWith("/video/")) return video(request, response);
  response.statusCode = 404;
  response.end();
}

function video(request: IncomingMessage, response: ServerResponse): void {
  const range = /^bytes=(\d+)-(\d*)$/.exec(request.headers.range ?? "");
  const from = range ? Number(range[1]) : 0;
  const to = range?.[2] ? Math.min(Number(range[2]) + 1, VIDEO.length) : VIDEO.length;
  if (from >= to) {
    response.writeHead(416, { "content-range": `bytes */${VIDEO.length}` });
    return void response.end();
  }
  response.writeHead(range ? 206 : 200, {
    "content-type": "video/x-matroska",
    "content-length": to - from,
    "accept-ranges": "bytes",
    ...(range && { "content-range": `bytes ${from}-${to - 1}/${VIDEO.length}` }),
  });
  response.end(VIDEO.subarray(from, to));
}

async function freePort(): Promise<number> {
  const probe = createServer().listen(0, "127.0.0.1");
  await once(probe, "listening");
  const address = probe.address();
  probe.close();
  if (address === null || typeof address === "string") throw new Error("no free port");
  return address.port;
}

const exe = process.platform === "win32" ? ".exe" : "";
const target =
  process.env.CARGO_TARGET_DIR ?? fileURLToPath(new URL("../../../target", import.meta.url));
const program = process.env.FILM_SERVER ?? join(target, "debug", `film-server${exe}`);
if (!existsSync(program)) {
  throw new Error(`${program} not found: run \`cargo build -p film-server\`, or set FILM_SERVER`);
}

const data = mkdtempSync(join(tmpdir(), "film-demo-"));
// With this file the backend leaves the vault of the system alone.
writeFileSync(join(data, "master.key"), randomBytes(32), { mode: 0o600 });

const addon = createServer((request, response) => {
  answer(`http://127.0.0.1:${request.socket.localPort}`, request, response);
}).listen(0, "127.0.0.1");
await once(addon, "listening");
const addonAddress = addon.address();
if (addonAddress === null || typeof addonAddress === "string") throw new Error("no addon port");

const token = execFileSync(program, ["token", "--data-dir", data], {
  encoding: "utf8",
  stdio: ["ignore", "pipe", "ignore"],
}).trim();
const port = await freePort();
const backend = spawn(
  program,
  ["--data-dir", data, "--listen", `127.0.0.1:${port}`, "--allow-origin", "http://localhost:5173"],
  { stdio: ["ignore", "pipe", "ignore"] },
);
try {
  await new Promise<void>((ready, failed) => {
    createInterface({ input: backend.stdout }).on("line", (line) => {
      if (line.startsWith("listening on")) ready();
    });
    backend.once("error", failed);
    backend.once("exit", (code) => failed(new Error(`the backend stopped with code ${code}`)));
  });
  await runScenarios({
    baseUrl: `http://127.0.0.1:${port}`,
    token,
    addonLink: `http://127.0.0.1:${addonAddress.port}/manifest.json`,
  });
} finally {
  if (backend.exitCode === null && backend.kill()) await once(backend, "exit");
  addon.closeAllConnections();
  addon.close();
  rmSync(data, { recursive: true, force: true, maxRetries: 5 });
}
