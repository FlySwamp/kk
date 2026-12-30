// The six scenarios of docs/interface.md, against a real backend.
import assert from "node:assert/strict";
import createClient from "openapi-fetch";
import type { components, paths } from "./api.d.ts";

type Schema = components["schemas"];
type Beat = Schema["Beat"];

const MINUTE = 60_000;
/** The demo videos are not real ones: the player says they last 20 minutes. */
const DURATION = 20 * MINUTE;
const TITLE = "demo:show";
const series = { type: "series", id: TITLE };

export async function runScenarios(demo: { baseUrl: string; token: string; addonLink: string }) {
  const { baseUrl } = demo;
  const api = createClient<paths>({
    baseUrl,
    headers: { Authorization: `Bearer ${demo.token}` },
  });

  function ok<T>(result: { data?: T; error?: Schema["Error"]; response: Response }): T {
    if (result.data === undefined) {
      assert.fail(`${result.response.url}: ${JSON.stringify(result.error)}`);
    }
    return result.data;
  }
  function done(result: { error?: Schema["Error"]; response: Response }): void {
    assert.ok(result.response.ok, `${result.response.url}: ${JSON.stringify(result.error)}`);
  }

  const changeSettings = (body: Record<string, unknown>) => api.PATCH("/v1/settings", { body });
  const keepClientState = (key: string, body: unknown) =>
    api.PUT("/v1/client-state/{client}/{key}", { params: { path: { client: "demo", key } }, body });

  // Live changes, read for as long as the scenarios run.
  const events: Schema["Event"][] = [];
  const stop = new AbortController();
  const stream = ok(await api.GET("/v1/events", { parseAs: "stream" }));
  assert.ok(stream);
  const listening = (async () => {
    // Cancelling through the pipe closes the connection; the signal of the request does not always.
    const stoppable = stream.pipeThrough(new TransformStream(), { signal: stop.signal });
    for await (const event of messages<Schema["Event"]>(stoppable)) events.push(event);
  })().catch((error: unknown) => {
    if (!stop.signal.aborted) throw error;
  });
  async function announced(wanted: (event: Schema["Event"]) => boolean): Promise<void> {
    for (let tries = 0; !events.some(wanted); tries++) {
      assert.ok(tries < 250, `event never received, got ${JSON.stringify(events)}`);
      await new Promise((later) => setTimeout(later, 20));
    }
  }

  const play = async (episode: number, more: Partial<Schema["PlayRequest"]> = {}) =>
    ok(
      await api.POST("/v1/play", {
        body: { type: "series", video_id: `${TITLE}:${episode}`, title_id: TITLE, ...more },
      }),
    );
  const tell = async (session: string, beat: Beat) =>
    ok(
      await api.POST("/v1/sessions/{session}/progress", {
        params: { path: { session } },
        body: beat,
      }),
    );
  const playing = (n: number, at_ms: number, position_ms: number): Beat => ({
    n,
    at_ms,
    position_ms,
    duration_ms: DURATION,
    state: "playing",
  });

  // 1. Add an addon.
  await announced((event) => event.type === "resync");
  const health = ok(await api.GET("/v1/health"));
  assert.equal(health.status, "ok");
  const refused = await api.POST("/v1/addons", { body: { link: "http://127.0.0.1:9/x.json" } });
  assert.ok(refused.error);
  assert.ok(refused.error.code.startsWith("upstream_") || refused.error.code === "addon_invalid");
  const addon = ok(await api.POST("/v1/addons", { body: { link: demo.addonLink } }));
  assert.equal(addon.name, "Demo");
  assert.equal(ok(await api.GET("/v1/addons")).length, 1);
  await announced((event) => event.type === "addons_changed");
  console.log(`1. addon ajouté : ${addon.name}, donne ${addon.resources.join(", ")}`);

  // 2. Show the home page.
  const home = ok(await api.GET("/v1/home"));
  const catalog = home.rows.find((row) => row.kind === "catalog");
  assert.ok(catalog, "no row for the catalog of the addon");
  assert.equal(catalog.items[0]?.title.id, TITLE);
  const rows = ok(
    await api.PATCH("/v1/home/rows", {
      body: [{ id: catalog.id, position: 0, name: "Ma rangée" }],
    }),
  );
  assert.equal(rows[0]?.id, catalog.id);
  await announced((event) => event.type === "content_updated" && event.path === "/v1/home");
  assert.equal(ok(await api.GET("/v1/home")).rows[0]?.name, "Ma rangée");
  console.log(`2. accueil : ${home.rows.map((row) => row.kind).join(", ")} ; rangée déplacée`);

  // 3. Play.
  const meta = ok(await api.GET("/v1/meta/{type}/{id}", { params: { path: series } }));
  assert.equal(meta.episodes.length, 3);
  const video = { type: "series", video_id: `${TITLE}:1` };
  const sse = ok(
    await api.GET("/v1/streams/{type}/{video_id}", {
      params: { path: video },
      parseAs: "stream",
    }),
  );
  assert.ok(sse);
  const found: Schema["StreamsMessage"][] = [];
  for await (const message of messages<Schema["StreamsMessage"]>(sse)) {
    found.push(message);
    if (message.type === "done") break;
  }
  assert.deepEqual(
    found.map((message) => message.type),
    ["asking", "sources", "done"],
  );
  const shelves = ok(
    await api.GET("/v1/sources/{type}/{video_id}", {
      params: { path: video, query: { title_id: TITLE } },
    }),
  );
  assert.ok(shelves.complete);
  assert.deepEqual(
    shelves.shelves.map((shelf) => shelf.id),
    ["1080", "720"],
  );
  const choice = shelves.choices[0];
  assert.ok(choice);

  const first = await play(1);
  assert.ok(first.relayed, "a video on this machine goes through the backend");
  assert.ok(first.url.startsWith("/v1/media/"));
  assert.equal(first.source.id, choice.best_picture);
  assert.equal(first.resume ?? null, null);
  const part = await fetch(new URL(first.url, baseUrl), { headers: { range: "bytes=0-99" } });
  assert.equal(part.status, 206);
  assert.equal((await part.arrayBuffer()).byteLength, 100);
  // The player cannot read this one: ask for the next best.
  const second = await play(1, { exclude: [first.source.id] });
  assert.notEqual(second.source.id, first.source.id);
  const none = await api.POST("/v1/play", {
    body: { ...video, title_id: TITLE, exclude: [first.source.id, second.source.id] },
  });
  assert.equal(none.error?.code, "no_sources");

  const session = { path: { session: first.session_id } };
  const subtitles = ok(await api.GET("/v1/sessions/{session}/subtitles", { params: session }));
  const french = subtitles.languages[0]?.items[0];
  assert.equal(french?.language, "fr");
  const vtt = await (await fetch(new URL(french.url, baseUrl))).text();
  assert.ok(vtt.startsWith("WEBVTT"));
  done(
    await api.PUT("/v1/sessions/{session}/tracks", {
      params: session,
      body: { audio: "en", subtitles: "fr" },
    }),
  );
  console.log(`3. lecture : ${first.source.filename}, puis ${second.source.filename} ; sous-titres`);

  // 4. Follow. `at_ms` is the clock of the player: the demo does not really wait.
  await tell(first.session_id, playing(1, 0, 0));
  await tell(first.session_id, playing(2, 10 * MINUTE, 10 * MINUTE));
  // A jump: one message just before, one just after.
  await tell(first.session_id, playing(3, 10 * MINUTE, 10 * MINUTE));
  await tell(first.session_id, playing(4, 10 * MINUTE, 12 * MINUTE));
  const half = ok(
    await api.POST("/v1/sessions/{session}/stop", {
      params: session,
      body: { last: playing(5, 11 * MINUTE, 13 * MINUTE) },
    }),
  );
  assert.equal(half.watched_ms, 11 * MINUTE, "what was jumped over is not watched");
  assert.equal(half.finished, false);
  await announced((event) => event.type === "watching_changed" && event.title_id === TITLE);
  const continued = ok(await api.GET("/v1/continue"));
  assert.equal(continued[0]?.action.kind, "resume");

  const again = await play(1);
  assert.equal(again.resume?.position_ms, 13 * MINUTE - 5000);
  assert.equal(again.resume.ask, false);
  assert.equal(again.tracks?.subtitles, "fr");
  await tell(again.session_id, playing(1, 0, 13 * MINUTE));
  const end = await tell(again.session_id, {
    ...playing(2, 7 * MINUTE, DURATION),
    state: "ended",
  });
  assert.equal(end.finished, true);
  const state = ok(await api.GET("/v1/state/{type}/{id}", { params: { path: series } }));
  assert.equal(state.videos.find((v) => v.video_id === `${TITLE}:1`)?.watched, true);
  assert.equal(state.action?.video_id, `${TITLE}:2`);
  console.log(`4. suivi : reprise à 12 min 55 s, épisode 1 vu, ensuite ${state.action.video_id}`);

  // 5. Go on.
  const ending = { path: { session: again.session_id } };
  const segments = ok(await api.GET("/v1/sessions/{session}/segments", { params: ending }));
  assert.deepEqual(segments, []);
  let next = ok(await api.GET("/v1/sessions/{session}/next", { params: ending }));
  assert.equal(next.episode?.video_id, `${TITLE}:2`);
  assert.equal(next.show_at_ms, DURATION - 30_000);
  assert.equal(next.countdown_ms, 10_000);
  assert.equal(next.ask_still_watching, false);
  // Its source is looked for near the end.
  for (let tries = 0; !next.ready && tries < 250; tries++) {
    await new Promise((later) => setTimeout(later, 20));
    next = ok(await api.GET("/v1/sessions/{session}/next", { params: ending }));
  }
  assert.ok(next.ready);
  const following = await play(2, { autoplay: true });
  assert.deepEqual(following.reasons, ["prepared"]);
  console.log(`5. enchaînement : carte à 19 min 30 s, compte à rebours 10 s, épisode 2 prêt`);

  // 6. Settings.
  const schema = ok(await api.GET("/v1/settings/schema"));
  const resume = schema.find((setting) => setting.id === "playback.resume");
  assert.ok(resume && resume.kind === "choice");
  assert.deepEqual(resume.options, ["always", "ask", "never"]);
  const changed = ok(await changeSettings({ "playback.resume": "ask" }));
  assert.equal(changed["playback.resume"], "ask");
  await announced((event) => event.type === "settings_changed");
  const wrong = await changeSettings({ "playback.resume": "sometimes" });
  assert.equal(wrong.error?.code, "invalid_request");
  assert.equal(ok(await changeSettings({ "playback.resume": null }))["playback.resume"], "always");

  done(await keepClientState("theme", { posters: "large" }));
  const key = { path: { client: "demo", key: "theme" } };
  const kept = ok(await api.GET("/v1/client-state/{client}/{key}", { params: key }));
  assert.deepEqual(kept, { posters: "large" });
  done(await api.DELETE("/v1/client-state/{client}/{key}", { params: key }));
  console.log(`6. réglages : ${schema.length} réglages décrits, un changé puis remis, apparence`);

  stop.abort();
  await listening;
}

/** The messages of a `text/event-stream`, one JSON value each. */
async function* messages<T>(stream: ReadableStream<Uint8Array>): AsyncGenerator<T> {
  const decoder = new TextDecoder();
  let text = "";
  for await (const chunk of stream) {
    text += decoder.decode(chunk, { stream: true });
    const blocks = text.split("\n\n");
    text = blocks.pop() ?? "";
    for (const block of blocks) {
      // Lines starting with `:` only keep the connection open.
      const data = block.split("\n").find((line) => line.startsWith("data:"));
      if (data === undefined) continue;
      // The type comes from the contract: nothing checks it here.
      const message: T = JSON.parse(data.slice(5));
      yield message;
    }
  }
}
