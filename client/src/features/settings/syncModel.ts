// Settings → Shared sessions (D160): what /api/settings/sync answers and the status line.
// No imports, so plain node runs it (test/syncModel.test.ts).

export interface SyncView {
  enabled: boolean;
  enabledSet: boolean | null;
  hubUrl: string | null;
  defaultHub: string | null;
  hub: string | null;
  routerMode: boolean;
  signedIn: boolean;
  username: string | null;
  deviceName: string;
  status: { state: string; hub: string | null; error: string | null; sessions: number };
}

export function syncStatusLine(s: SyncView): { badge: string; text: string; bad: boolean } {
  const st = s.status;
  switch (st.state) {
    case "linked":
      return { badge: "Syncing", text: `${st.sessions} session${st.sessions === 1 ? "" : "s"} shared with ${st.hub ?? s.hub ?? "the hub"}.`, bad: false };
    case "connecting":
      return { badge: "Connecting", text: st.error ?? "Linking to the web UI host…", bad: false };
    case "signed-out":
      return { badge: "Sign in", text: st.error ?? "Sign in with Abhoth to sync this device.", bad: !!st.error };
    case "no-hub":
      return { badge: "No host", text: "Set the web UI host (or connect to a router that names one).", bad: false };
    case "error":
      return { badge: "Retrying", text: st.error ?? "The link failed; retrying.", bad: true };
    default:
      return { badge: "Off", text: s.routerMode ? "Sync is off." : "Sync is off (it turns on by itself in router mode once the web UI host is known).", bad: false };
  }
}
