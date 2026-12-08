---
type: skill
title: Release checks
permalink: agent-skills/release-checks
tags:
- release
- ops
status: stable
recorded_at: 2026-12-01
salience: 6
name: release-checks
description: 'Runs the release checks before a tag: version pins, notes file and a clean tree. Use it before you merge a release.'
version: 1.2.0
license: MIT
compatibility: Needs bash and git
allowed-tools:
- Bash
- Read
metadata:
  provision: optional
  owner: ops
  review:
    every: 90d
    by: [release-team, ops]
---

# Release checks

Run [the check script](../assets/skills/release-checks/scripts/check.sh) from the repo root.
Read [the guide](assets/skills/release-checks/references/guide.md#steps) first.

The flow chart lives in [another asset](../assets/diagrams/release-flow.png).
Background is in [[Release Notes]] and in [[Release Process|the process]].

```sh
bash assets/skills/release-checks/scripts/check.sh
```
