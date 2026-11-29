import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "@/lib/api";
import { GlancePage } from "@/pages/supervisor/glance/GlancePage";
import { KeyRequests, RouterActivityPane, RouterOverviewPane } from "@/features/router/RouterPanes";
import { cn } from "@/lib/utils";

type Seg = "servers" | "router" | "jobs" | "approvals";

/**
 * Sothoth admin (D160) at phone size: the servers and cards (the supervisor's Glance feed), the
 * router's state and engines, its jobs and activity, and the key requests waiting for approval.
 * The same panes as the desktop's settings, one at a time.
 */
export function AdminPage() {
  const info = useQuery({ queryKey: ["info"], queryFn: api.info, staleTime: 60000 });
  const glance = !!info.data?.glance;
  const router = !!info.data?.router;
  const segs: { id: Seg; label: string; on: boolean }[] = [
    { id: "servers", label: "Servers", on: glance },
    { id: "router", label: "Sothoth", on: router },
    { id: "jobs", label: "Jobs", on: router },
    { id: "approvals", label: "Approvals", on: true },
  ];
  const shown = segs.filter((s) => s.on);
  const [seg, setSeg] = useState<Seg>(glance ? "servers" : router ? "router" : "approvals");
  const current = shown.some((s) => s.id === seg) ? seg : (shown[0]?.id ?? "approvals");
  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="admin-page">
      <div className="flex shrink-0 gap-1 overflow-x-auto border-b px-2 py-2" role="tablist">
        {shown.map((s) => (
          <button
            key={s.id}
            role="tab"
            aria-selected={current === s.id}
            className={cn("min-h-10 shrink-0 rounded-full px-4 text-sm", current === s.id ? "bg-primary text-primary-foreground" : "bg-muted text-muted-foreground")}
            onClick={() => setSeg(s.id)}
            data-testid={`admin-${s.id}`}
          >
            {s.label}
          </button>
        ))}
      </div>
      <div className="mobile-pane min-h-0 flex-1 overflow-y-auto">
        {current === "servers" && glance && <GlancePage streamUrl="/api/glance/stream" historyUrl="/api/glance/history" admin />}
        {current === "router" && (
          <div className="p-3">
            <RouterOverviewPane />
          </div>
        )}
        {current === "jobs" && (
          <div className="flex h-full min-h-0 flex-col">
            <RouterActivityPane />
          </div>
        )}
        {current === "approvals" && (
          <div className="p-3">
            <KeyRequests onApproved={() => {}} />
          </div>
        )}
      </div>
    </div>
  );
}
