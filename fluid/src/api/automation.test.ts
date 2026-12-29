import { describe, expect, it } from "vitest";

import { runUsageSentence } from "./automation";
import type { LoopRun, LoopRunUsage } from "./model";

const run = (usage?: LoopRunUsage[] | null): LoopRun => ({
  started_at: "2026-12-28T08:00:00Z",
  ended_at: "2026-12-28T08:05:00Z",
  runner: "n8n",
  account: null,
  agent: null,
  outcome: "done",
  done: 2,
  left: 0,
  judgment_waiting: 0,
  summary: "",
  pr_url: null,
  ...(usage === undefined ? {} : { usage }),
});

/** One model with all four kinds of tokens, 120,000 in all. */
const model = (over: Partial<LoopRunUsage> = {}): LoopRunUsage => ({
  model: "claude-sonnet-5-6",
  input: 20_000,
  output: 5_000,
  cache_read: 90_000,
  cache_write: 5_000,
  cost_microusd: 420_000,
  billing: "api",
  ...over,
});

/** One model that used input tokens only. */
const small = (input: number, cost: number | null): LoopRunUsage => ({
  model: "claude-haiku-5-5",
  input,
  cost_microusd: cost,
});

describe("runUsageSentence", () => {
  it.each<[string, LoopRunUsage[] | null | undefined]>([
    ["no field", undefined],
    ["null", null],
    ["an empty list", []],
    [
      "no tokens at all",
      [{ model: "claude-sonnet-5-6", cost_microusd: 420_000 }],
    ],
    ["only zeros", [small(0, 0)]],
  ])("says nothing for %s", (_, usage) => {
    expect(runUsageSentence(run(usage))).toBeNull();
  });

  it.each<[string, LoopRunUsage[], string]>([
    ["paid per call", [model()], "The run used 120,000 tokens, about $0.42."],
    [
      "no billing",
      [model({ billing: null })],
      "The run used 120,000 tokens, about $0.42.",
    ],
    [
      "a plan",
      [model({ billing: "plan" })],
      "The run used 120,000 tokens on a Claude plan (about $0.42 at API prices).",
    ],
    [
      "two models",
      [small(100_000, 400_000), small(20_000, 20_000)],
      "The run used 120,000 tokens, about $0.42.",
    ],
    [
      "one model without a cost",
      [small(100_000, 400_000), small(20_000, null)],
      "The run used 120,000 tokens.",
    ],
    [
      "a plan without a cost",
      [model({ billing: "plan", cost_microusd: null })],
      "The run used 120,000 tokens on a Claude plan.",
    ],
    [
      "a cost of 0 beside tokens",
      [model({ cost_microusd: 0 })],
      "The run used 120,000 tokens.",
    ],
    [
      "only one of two models on a plan",
      [
        { ...small(100_000, 400_000), billing: "plan" },
        { ...small(20_000, 20_000), billing: "api" },
      ],
      "The run used 120,000 tokens, about $0.42.",
    ],
    [
      "less than a cent",
      [model({ cost_microusd: 4_000 })],
      "The run used 120,000 tokens, less than $0.01.",
    ],
    [
      "less than a cent on a plan",
      [model({ cost_microusd: 4_000, billing: "plan" })],
      "The run used 120,000 tokens on a Claude plan (less than $0.01 at API prices).",
    ],
    [
      "exactly one cent",
      [model({ cost_microusd: 10_000 })],
      "The run used 120,000 tokens, about $0.01.",
    ],
    [
      "just below one cent",
      [model({ cost_microusd: 9_999 })],
      "The run used 120,000 tokens, less than $0.01.",
    ],
    [
      "a large run",
      [small(12_345_678, 1_234_500_000)],
      "The run used 12,345,678 tokens, about $1,234.50.",
    ],
    ["one token", [small(1, null)], "The run used 1 token."],
  ])("words %s", (_, usage, sentence) => {
    expect(runUsageSentence(run(usage))).toBe(sentence);
  });
});
