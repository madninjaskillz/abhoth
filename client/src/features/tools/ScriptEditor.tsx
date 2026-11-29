// The Python editor of a script tool (Monaco from the bundle; loaded only when a script is edited).
import Editor from "@monaco-editor/react";
import { EDITOR_OPTIONS } from "@/lib/monaco";

export default function ScriptEditor({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  return (
    <div className="h-80 overflow-hidden rounded-md border" data-testid="script-editor">
      <Editor
        language="python"
        theme="openorca"
        value={value}
        onChange={(v) => onChange(v ?? "")}
        options={{ ...EDITOR_OPTIONS, wordWrap: "on", tabSize: 4, insertSpaces: true }}
      />
    </div>
  );
}
