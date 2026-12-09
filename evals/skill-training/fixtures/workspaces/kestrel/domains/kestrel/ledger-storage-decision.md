---
type: decision
title: Ledger storage decision
permalink: ledger-storage-decision
tags:
- decision
- ledger
- database
status: stable
recorded_at: 2026-11-30
generated: { by: process:crystalline-cli, at: 2026-12-09T11:41:46.365717+00:00 }
---

Postgres or DynamoDB for the ledger service.

- [decision] On 2026-04-02 we decided the ledger moves to Postgres on the existing Tallis cluster, not DynamoDB #ledger
- [fact] Month-end batch postings reach 4,000 rows in one transaction, more than a DynamoDB transaction holds #ledger
- [fact] Priya Ndiaye owns the decision and the ledger schema #ledger
