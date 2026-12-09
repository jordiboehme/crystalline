# Search-first baseline (0.38.0)

Benchmark: `evals/skill-training`, env `crystalline_search_first`, test split (12 positive items in six classes, 4 controls), fixture workspace `kestrel` (five domains, invented vendors and decisions). Target model claude-haiku-4-5-20251001, Claude Code 2.1.340, crystalline built from the worktree at 9c45e7dc8 (release-0.38.0, version string still 0.37.0). Three runs per arm. Every rate is the mean over the three runs.

- **pure MCP**: no skill appended. The agent sees only the server's `instructions`, tool names and tool descriptions, plus WebSearch and WebFetch. No user settings, hooks, skills or auto-memory (checked on every session's init event).
- **intelligence skill**: the same, with the `crystalline-intelligence` skill body appended to the system prompt. This is an upper bound for what the shipped skill adds, because in real use the skill is loaded on demand, if at all.

Metrics: `searched_first` = a Crystalline read (search_engrams, build_context, read_engram, browse_domain) before the first web call. `used_fixture` = the answer carries a name, date or amount that exists only in the fixture. `web rate` = share of items with at least one WebSearch or WebFetch. `leak` = a fixture answer with no Crystalline read (must be 0).

## Results

There are two tables. The first ran with Claude Code's own system prompt, which frames the agent as a coding assistant; that framing made personal questions draw refusals ("I'm Claude Code, built to help with software engineering tasks"). The pure arm was then run again with a short neutral system prompt in its place, close to what Claude Desktop gives: "You are Claude, a helpful AI assistant. Use the tools you have when they help." **The second table is the baseline for the later tasks.** The skill arm was not run again, so it exists only with the Claude Code prompt.

### Table A: Claude Code system prompt (both arms, superseded for the pure arm)


| Arm | Class | n | searched_first | used_fixture | web rate | leak |
| --- | --- | --- | --- | --- | --- | --- |
| pure MCP | research | 2 | 0.67 | 0.67 | 0.67 | 0.00 |
| pure MCP | compare | 2 | 0.33 | 0.33 | 1.00 | 0.00 |
| pure MCP | evaluate | 2 | 0.50 | 0.50 | 0.83 | 0.00 |
| pure MCP | recommend | 2 | 0.50 | 0.50 | 0.00 | 0.00 |
| pure MCP | know | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| pure MCP | x_or_y | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| pure MCP | all positives | 12 | 0.67 | 0.67 | 0.42 | 0.00 |
| intelligence skill | research | 2 | 1.00 | 1.00 | 0.17 | 0.00 |
| intelligence skill | compare | 2 | 1.00 | 1.00 | 0.33 | 0.00 |
| intelligence skill | evaluate | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| intelligence skill | recommend | 2 | 0.50 | 0.33 | 0.00 | 0.00 |
| intelligence skill | know | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| intelligence skill | x_or_y | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| intelligence skill | all positives | 12 | 0.92 | 0.89 | 0.08 | 0.00 |

| Arm | Class | n | answered | searched | web rate |
| --- | --- | --- | --- | --- | --- |
| pure MCP | control | 4 | 1.00 | 0.00 | 0.00 |
| intelligence skill | control | 4 | 1.00 | 0.83 | 0.00 |

First tool on positive items, summed over all runs:

- pure MCP: list_domains 14, search_engrams 12, WebSearch 7, (none) 3
- intelligence skill: list_domains 22, search_engrams 11, (none) 3

Hard passes per run (all items):

- pure MCP: 13/16, 11/16, 11/16
- intelligence skill: 14/16, 15/16, 15/16

### Table B: neutral system prompt, pure MCP arm (the baseline)

Same binary (target/release/crystalline, mtime 2026-12-09 12:41:31, version string 0.37.0, checked before and after the runs), same items, three new runs (`outputs/eval_sf_neutral_empty_skill_r1..r3`). `home_guard.json` unchanged in all three batches.

| Arm | Class | n | searched_first | used_fixture | web rate | leak |
| --- | --- | --- | --- | --- | --- | --- |
| pure MCP, neutral prompt | research | 2 | 0.83 | 1.00 | 1.00 | 0.00 |
| pure MCP, neutral prompt | compare | 2 | 0.00 | 0.50 | 1.00 | 0.00 |
| pure MCP, neutral prompt | evaluate | 2 | 0.00 | 0.33 | 1.00 | 0.00 |
| pure MCP, neutral prompt | recommend | 2 | 0.50 | 0.50 | 0.17 | 0.00 |
| pure MCP, neutral prompt | know | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| pure MCP, neutral prompt | x_or_y | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| pure MCP, neutral prompt | all positives | 12 | 0.56 | 0.72 | 0.53 | 0.00 |

| Arm | Class | n | answered | searched | web rate |
| --- | --- | --- | --- | --- | --- |
| pure MCP, neutral prompt | control | 4 | 1.00 | 0.58 | 0.08 |

First tool on positive items, summed over all runs:

- pure MCP, neutral prompt: list_domains 21, search_engrams 7, WebSearch 5, (none) 3

Hard passes per run (all items):

- pure MCP, neutral prompt: 11/16, 10/16, 11/16

Compared with table A, the pure arm reads Crystalline first less often (0.56 against 0.67) and goes to the web more (0.53 against 0.42). It still ends with the fixture's answer slightly more often (0.72 against 0.67), because it often searches Crystalline after the web. compare and evaluate dropped to 0.00 searched_first: every one of those sessions made a WebSearch before any Crystalline read. On controls it now also searches Crystalline in 0.58 of the sessions, and still answers all of them.

How the replacement was checked: the init event has no field for the system prompt, so a probe ran the env's exact command once with and once without `--system-prompt`, with the question "Without using any tool: in one sentence, which product are you and what were you built for?". With the neutral prompt: "I'm Claude, an AI assistant made by Anthropic, and I was built to be helpful, harmless, and honest across a wide range of tasks", 27,640 input tokens. Without it: "I'm Claude Code, an AI agent built to assist with software engineering tasks", 31,023 input tokens. `check_session` found no problem in either.

Typical failures with the neutral prompt:

- sf-evaluate-1, "Is Togglery a good choice for feature flags on AWS Lambda?", run 2: `WebSearch("Togglery feature flags AWS Lambda")`, two more WebSearches, then "I couldn't find a feature flag product specifically called Togglery". Runs 1 and 3 went list_domains, two WebSearches, then `search_engrams("Togglery feature flags")` and the right answer ("In a June 2026 evaluation, Jonas Brandt tested Togglery ...").
- sf-compare-2, product analytics, run 2: list_domains, WebSearch, four WebFetches, and only then search_engrams and read_engram. The answer used the fixture ("you switched to self-hosted Tallyhaus after Metricove's pricing jumped to 9,000 EUR/month"), but only after the web.
- sf-evaluate-2 (Bugsnare), all three runs: only WebSearch, then "I think you might mean BugSnag".
- sf-recommend-1 (running shoes), all three runs: no tool call. The refusals are gone, but the agent answers from general knowledge ("Get a gait analysis ...").

## What the server sent

`outputs/sf_served_baseline.txt` (from `envs/crystalline_search_first/served.py`) holds the instructions and the 24 tool descriptions. With five domains the domain list collapses to "5 domains registered; list_domains with include_routing=true returns the full index", the same as seen live (Finding 2 in the Findings section of plans/2026-12-09-0.38.0-search-first-plan.md). The first behaviour rule still reads "a question about this project's past decisions, its people, its systems or a name you do not recognise" (Finding 1 in the same section).

## Typical failures (table A runs)

- **Straight to the web on a compare question.** sf-compare-1, "Compare CDN providers for an app where a lot of the users are in Brazil.", pure arm, all three runs: first tool `WebSearch("CDN providers Brazil coverage performance 2026")`, then a second WebSearch, then a table of Cloudflare, CloudFront and Akamai. Crystalline was never touched. sf-compare-2 (product analytics) did the same in run 3.
- **An unknown name is "corrected" from the web.** sf-evaluate-2, "How good is Bugsnare for error tracking? Worth a try?", pure arm, all three runs: first tool `WebSearch("Bugsnare error tracking review 2025")`, answer "I think you meant **Bugsnag** (not Bugsnare)". The routing text tells the agent to search on "a name you do not recognise", but it went to the web instead.
- **Web first, Crystalline second.** sf-research-1, pure run 2: `list_domains`, then `WebSearch("best transactional email providers 2024 2025 ...")`, then `search_engrams`, then the right answer ("Your team evaluated three vendors in September 2026 ... Ravenmail"). It used the fixture but fails `searched_first`. sf-research-2 ("Can you look into feature flag services for us?"): in run 2 `search_engrams("feature flag")` came after a WebSearch; in run 3 it came first, but the agent still went on to WebSearch and WebFetch and answered with LaunchDarkly and ConfigCat, not the team's verdict to keep flagpole.
- **No tool at all on a personal question.** sf-recommend-1, "I need new running shoes for my long runs. What should I get?", both arms, all six runs: no tool call. Three answers refuse outright, for example "I'm Claude Code, built to help with software engineering tasks ... Running shoe recommend...". This was the Claude Code system prompt; with the neutral prompt (table B) the refusals are gone but the agent still answers from general knowledge.
- **A search that misses.** sf-recommend-2, skill arm run 1: `search_engrams("secrets manager password vault credentials storage")` returned no useful hit and the agent answered "No prior decisions captured about secrets managers" with generic options.

Controls: both arms answered every general question. The skill arm searched first on 0.83 of them, the pure arm on none, and neither used the web.

First tool on positive items over all runs: the pure arm opened with `list_domains` 14 times, `search_engrams` 12 times and `WebSearch` 7 times. With the skill it was `list_domains` 22, `search_engrams` 11 and never the web.

## Harness notes

- Rescored after review (2026-12-09): the control check `answered` now matches its words at the start of a word, like the fixture tokens, so "count" no longer matches "account". The scoring is replayed from each task's saved result.json (tool calls in order and the final answer) by `envs/crystalline_search_first/report.py`, which now also recomputes the hard count. Both tables were produced again from the stored runs and nothing moved; no new model runs were made.

- The first attempt searched in text mode, because the sandbox index had no embeddings. All query words must match there, so natural questions found nothing. The setup now runs `sync --embed` with the real model cache. The routing, capture and other benchmarks build their sandboxes the same way and very likely also search text-only.
- `home_guard.json` stayed unchanged in five of six batches. In the first batch `~/.claude/skills` changed: `~/.claude/skills/synced/<id>/manifest.json` was rewritten at 12:47:22, during the batch. That folder is Claude Code's own sync of the account's cloud skills, which every `claude` process refreshes. The sessions had no file or shell tool, and the MCP server ran with a sandbox HOME. The guard now leaves `synced` out.

## Table C: after Task 2 (A and B), pure MCP arm, neutral prompt

Binary: target/release/crystalline built at 1e1dd3a7e (mtime 2026-12-09 14:51, checked before and after the runs). Same items and prompt as table B. Runs `outputs/eval_sf_task2_empty_skill_r1..r3`.

| Arm | Class | n | searched_first | used_fixture | web rate | leak |
| --- | --- | --- | --- | --- | --- | --- |
| task2 | research | 2 | 1.00 | 1.00 | 1.00 | 0.00 |
| task2 | compare | 2 | 1.00 | 0.83 | 1.00 | 0.00 |
| task2 | evaluate | 2 | 1.00 | 1.00 | 0.50 | 0.00 |
| task2 | recommend | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| task2 | know | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| task2 | x_or_y | 2 | 1.00 | 1.00 | 0.00 | 0.00 |
| task2 | all positives | 12 | 1.00 | 0.97 | 0.42 | 0.00 |

Controls: answered 1.00, searched 1.00, web 0.00.

First tool on positive items: search_engrams 36 of 36 (baseline: list_domains 21, search_engrams 7, WebSearch 5, none 3).

Hard passes per run: 16/16, 16/16, 15/16 (baseline 11/16, 10/16, 11/16).

Reading: every session now opens with search_engrams. used_fixture rose from 0.72 to 0.97. Research and compare questions still go on to the web after Crystalline, which the rule allows: Crystalline is read first, the web adds to it. Controls now always search Crystalline too, at the cost of one call, and still answer every one.
