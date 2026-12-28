# Conformance cases

These cases define how Scenarify matches JSON, expands tokens, reads paths and applies patches. Every implementation
runs the same files, so the C# and Rust versions cannot drift apart. The runners are
`tst/Scenarify.UnitTests/ConformanceTests.cs` and `rust/crates/scenarify/tests/conformance.rs`.

When you change one of these behaviours, change the case here first.

| File | A case says |
|---|---|
| `match.json` | Comparing `actual` with `expected` under `options` gives exactly these `mismatches`, in this order. A mismatch with only a `path` leaves its wording free |
| `expand.json` | Expanding the tokens in `json` or `text` gives `result` |
| `paths.json` | Running `operation` (`single`, `select`, `project`, `remove`) on `root` gives `result`. `project` may take several `paths`; the others take one |
| `patch.json` | Merging `patch` into `target` gives `result` |

## Rules for a runner

- `errorContains` replaces the result: the operation must fail, and its message must contain each text.
- Fail on a field you do not know, and on a file with no cases.
- Each case starts with `brand` = `sbx`, `customerId` = `c1` and `now` = `2026-09-15T10:00:00Z`.
- `variables` are JSON values. `sources` are variables held as JSON text, resolved each time they are used. `locals` are a
  scope on top of both.
- Compare results as JSON: property order does not matter and numbers compare by value. A string never equals a number.
- Keep property order when parsing, and keep every digit of a number. The mismatch and `select` orders depend on the
  first, and the large-number cases on the second.

## Left undefined

- Numbers with more than 28 significant digits, unless a case covers them. C# compares as `decimal`, then as `double`.
- Timestamps with no offset. C# reads them in the machine's time zone.
- Date formats other than ISO 8601. C# accepts more of them for `{{any:datetime}}`.
