---
type: decision
title: Transactional email vendor comparison
permalink: transactional-email-vendor-comparison
tags:
- vendor
- email
- evaluation
status: stable
recorded_at: 2026-11-30
generated: { by: process:crystalline-cli, at: 2026-12-09T11:41:46.298610+00:00 }
---

In September 2026 we compared three vendors for receipts and password reset mails. Ines Kowalczyk ran a two-week trial of each.

- [fact] Quillpost is the cheapest at 0.40 EUR per 1000 mails but has no EU data residency #email
- [fact] Sendloft delivered bounce webhooks up to 40 minutes late during the trial #email
- [fact] Ravenmail runs an EU region in Frankfurt, delivers webhooks in under 5 seconds and costs 0.65 EUR per 1000 mails #email
- [decision] Verdict on 2026-09-18: Ravenmail. Quillpost failed the data residency requirement and Sendloft the webhook latency requirement #email
