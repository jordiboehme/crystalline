---
type: decision
title: Feature flag service evaluation
permalink: feature-flag-service-evaluation
tags:
- vendor
- flags
- evaluation
status: stable
recorded_at: 2026-11-30
generated: { by: process:crystalline-cli, at: 2026-12-09T11:41:46.320832+00:00 }
---

Jonas Brandt evaluated two hosted feature flag services against our own flagpole library in June 2026.

- [fact] The Togglery SDK added 180 ms of cold start to our Lambda functions #flags
- [fact] Flagwell prices per monthly active user, which came to 2,400 USD per month at our volume #flags
- [decision] Verdict on 2026-06-11: keep the in-house flagpole library and look again in 2027 #flags
