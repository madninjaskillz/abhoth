// Where a prompt came from, as the chat labels it (no imports: node's test runner loads this
// file as it is). A session can be shared (remote tabs, remote.rs): the web UI's prompts arrive
// as "web", a desktop's remote tab's as "desktop", the phone's as "phone", the terminal's as
// "tui". Prompts from where you are typing get no label.

/** The label under a user message ("from the web"), or null when it came from here. */
export function promptSourceLabel(source: string | null | undefined, remoteTab: boolean): string | null {
  if (!source) return null;
  const here = remoteTab ? "desktop" : "web";
  return source === here ? null : `from the ${source}`;
}
