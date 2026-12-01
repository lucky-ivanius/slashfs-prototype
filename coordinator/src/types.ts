import type { Hex } from "viem";

import type { AgentDrive } from "./durable-objects/workspace-state.ts";

export type Caller =
  | { kind: "member"; userId: string }
  | { kind: "agent"; workspaceId: string; agentId: Hex; drives: AgentDrive[] };

export type AppEnv = {
  Bindings: CloudflareBindings;
  Variables: {
    userId: string;
    caller: Caller;
  };
};
