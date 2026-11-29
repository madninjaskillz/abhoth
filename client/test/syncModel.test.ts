// Settings → Shared sessions (D160): the status line.
import { test } from "node:test";
import assert from "node:assert/strict";
import { syncStatusLine, type SyncView } from "../src/features/settings/syncModel.ts";

const view = (state: string, o: Partial<SyncView["status"]> = {}, v: Partial<SyncView> = {}): SyncView => ({
  enabled: true, enabledSet: null, hubUrl: null, defaultHub: "http://hub:8093", hub: "http://hub:8093", routerMode: true,
  signedIn: true, username: "admin", deviceName: "PC", status: { state, hub: "http://hub:8093", error: null, sessions: 0, ...o }, ...v,
});

test("the status line names what to do next", () => {
  assert.equal(syncStatusLine(view("linked", { sessions: 1 })).text, "1 session shared with http://hub:8093.");
  assert.equal(syncStatusLine(view("linked", { sessions: 3 })).badge, "Syncing");
  assert.equal(syncStatusLine(view("signed-out")).bad, false);
  assert.equal(syncStatusLine(view("signed-out", { error: "revoked" })).bad, true);
  assert.equal(syncStatusLine(view("error", { error: "down" })).text, "down");
  assert.match(syncStatusLine(view("off", {}, { routerMode: false })).text, /router mode/);
  assert.equal(syncStatusLine(view("no-hub")).badge, "No host");
});
