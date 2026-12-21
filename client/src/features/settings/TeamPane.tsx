import { Users } from "lucide-react";

/**
 * Settings › Team: a pointer. Teams are each user's own now (docs/design/TEAMS.md), chosen and
 * edited from the mode chip above the prompt box.
 */
export function TeamPane() {
  return (
    <div className="space-y-2 px-4 py-3 text-sm" data-testid="team">
      <h3 className="flex items-center gap-1.5 text-sm font-semibold">
        <Users className="size-4 text-muted-foreground" /> Team
      </h3>
      <p className="text-xs text-muted-foreground" data-testid="team-pointer">
        Teams are your own now: you can keep several (Game dev, Research…), each with its members, their prompts and models, and the
        member that leads. Open a project, tap the mode chip above the prompt box (Lead mode), and use its <b>Team</b> section: choose a
        team, <b>Edit team…</b>, or <b>New team</b> from the built-in starter team or a copy of one of yours.
      </p>
      <p className="text-xs text-muted-foreground">
        GPU layouts no longer carry team settings: the router's aliases big, fast, image and music still name what is loaded, and the
        Lead's model is set on the team.
      </p>
    </div>
  );
}
