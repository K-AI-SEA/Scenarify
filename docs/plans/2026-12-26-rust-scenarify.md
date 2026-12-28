# Rust Scenarify: viability plan

Date: 2026-12-26
Status: in progress. Steps 1 to 3 are done (2026-12-28); step 4 is not started.

## Summary

**A Rust version of Scenarify is viable, and the library is the small part.** The main cost is moving existing
scenarios out of C#.

- **Recommendation:** build the core and Redis parts only, then pilot them on one service before deciding on any
  migration.
- **For now:** service tests stay in C#. A project with Rust services then needs both the Rust and .NET SDKs, which is a
  known cost, accepted for the time being.

## Why do it, and why wait

**For**

- Services tested with Scenarify are moving to Rust, and the tests become the main reason to keep C#.
- One language means one SDK in CI and one set of tools for service authors.
- The hardest dependency exists: the [redisevents](https://crates.io/crates/redisevents) crate (0.5.5) is
  wire-compatible with the C# package.
- The crate name `scenarify` was free on crates.io when checked.

**Against, for now**

- While a service is being ported, the same unchanged C# test passing against the C# and Rust images is the proof that
  the port is correct. Rewriting the tests at the same time loses that.
- Nothing is blocked. Scenarify tests a service from outside, so the C# tests already run against Rust images.

## Scope

Port the core and Redis Streams: at most 3,200 lines of C#, not counting comments and blank lines. Use was measured by
text search in two private codebases with 115 Scenarify test projects and 2,058 scenarios. Other users of the NuGet
packages are not counted.

| Part | Use found | Decision |
|---|---|---|
| Scenario builder, HTTP and mock steps, JSON matching, tokens, `Eventually`, fixture | All 115 projects | Port |
| Redis Streams | 83 projects | Port |
| JSON snapshots | None | Leave out |
| Case records (`PostThenGet` and similar) | None | Leave out |
| Kafka, Event Hubs, Service Bus, Kinesis | None | Leave out |

Service Bus would be the hardest add-on to bring back: Microsoft's own
[Rust crate](https://github.com/Azure/azure-sdk-for-rust/tree/main/sdk/servicebus/azure_messaging_servicebus) says it
should not be used in production.

## Technical risks

| Risk | What we know | Answer |
|---|---|---|
| A shared fixture stops working between tests | Spike: each `#[tokio::test]` has its own runtime, and the fixture's background task stopped when the first test ended | Scenarify owns one runtime for the whole test process. This worked in the spike |
| The stream recorder misses or replays messages | Settled in step 3: `redisevents` fixes its start before it returns and can keep positions out of Redis. Starting from `Now` with nothing saved looks for the tail again when an error restarts the reader | The recorder keeps the positions in memory, so it carries on from the last message it saw |
| No teardown of the fixture | Spike: Rust never drops a static | No problem where compose owns the containers; elsewhere, an explicit cleanup hook |
| Large numbers compare as equal | Spike: two different 29-digit numbers compared equal with default `serde_json` | Turn on `arbitrary_precision` and compare as decimals |
| `cargo nextest` runs each test in its own process | Known behaviour, not tested here. The fixture would start once per test, and the `ConsecutiveTimeoutLimit` count would reset | Support `cargo test` only at first |
| C# code inside scenarios | About 930 steps are C# lambdas | Rewrite by hand. This is the main cost of a migration |

## What a test would look like

A test stays a plain function with the same Given, When, Then chain. `run()` blocks on the shared runtime, so test
authors write no async code for ordinary scenarios.

```rust
#[test]
fn order_created_then_listed() {
    fixture().scenario()
        .when(http::post("v1/orders/{{brand}}", "cases/create.json"))
        .capture("orderId", "$")
        .then(http::get("v1/orders/{{brand}}/{{orderId}}")
            .matches(r#"{ "status": "Pending" }"#))
        .run();
}
```

- JSON case files, tokens and MockServer files carry over unchanged.
- Stream message types become explicit strings, because Rust has no equivalent of the .NET full type name.

## Steps

The Rust code is in [`rust/`](../../rust/README.md) in this repository, so both versions run the same conformance files. It has
its own workflow and does not change the NuGet version.

1. **Shared conformance cases.** Turn the C# tests for matching, tokens and paths into JSON case files that both
   versions run. Done when the C# version passes them all. This is useful even if the Rust version stops here.
   **Done 2026-12-28:** 130 cases in [`conformance/`](../../conformance/README.md), run by `ConformanceTests.cs`.
2. **Core crate.** Build the scenario builder, HTTP and mock steps, JSON matching, `Eventually` and the fixture. Done
   when every shared case passes, and the HTTP and mock tests pass against a real MockServer.
   **Done 2026-12-28:** all 130 cases pass, and the HTTP and mock tests pass against MockServer 5.15 and the Rust
   `mock-server`.
3. **Redis crate.** Settle the open recorder question first, then build the sender, recorder and steps. Done when each C#
   stream test has a passing Rust equivalent, including topics with two partitions.
   **Done 2026-12-28:** [`scenarify-redis`](../../rust/crates/scenarify-redis/README.md). The one C# test with no equivalent
   checks that a message type is given, which the compiler now does.
4. **Pilot.** Convert the tests of one mid-sized service that uses both streams and mocks, and run both suites against
   the same image. Then break the service on purpose in a few places. Done when we know which faults each suite catches.

## Go or stop

Continue after the pilot only if all three hold. Otherwise keep the C# version.

- The Rust suite catches every fault the C# suite catches.
- CI for the pilot service takes no longer than it does today.
- Most of its scenarios convert mechanically, without redesign.

If it passes, write new tests in Rust and convert old ones when their service changes. Where services are still being
ported, the C# tests stay until the ports are done.

When to start is open. Nothing depends on it today; the cost of waiting is keeping both SDKs.
