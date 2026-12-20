// The router's models and cards for a project's session, shared by the status strip, the model
// picker, the thinking blocks and the tabs (one cached read through this server: it loads nothing).
import { useMemo } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "@/lib/api";
import { titleIndex, type TitleIndex } from "@/lib/modelNames";

export function useRouterModels(pid: string, enabled: boolean, poll = false) {
  return useQuery({
    queryKey: ["project-models", pid],
    queryFn: () => api.projectModels(pid),
    enabled,
    staleTime: 10000,
    retry: false,
    // The strip follows the cards; a server that isn't a router answers an error: stop asking.
    refetchInterval: poll ? (q) => (q.state.error ? false : 15000) : false,
  });
}

/** The router's model titles for this project's session (empty until listed, or without a router). */
export function useModelTitles(pid: string, enabled = true): TitleIndex {
  const models = useRouterModels(pid, enabled);
  const list = models.data?.models;
  return useMemo(() => titleIndex(list), [list]);
}
