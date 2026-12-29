# OpenAssessor stage 1 plan

Replaces the earlier version of the same date. Spec: `docs/superpowers/specs/2026-12-29-openassessor-design.md`.

Rules: no commit or staging without the owner's say-so, no attribution trailers, no county records in the repository, and
reuse before writing. Finish each task with `cargo fmt`, all tests and `cargo clippy --workspace --all-targets -- -D warnings`.

## The file between the two tasks: `sources.json`

```json
{ "parcels":   [ { "id": "us/ga/polk", "area": "13233", "layer": "https://…/MapServer/0", "website": "https://…",
                   "publisher": "Polk County", "pid": "PARCEL_NO" } ],
  "addresses": [ { "id": "us/ga/polk", "area": "13233", "layer": "https://…/MapServer/0", "filter": "STATUS = 'ACTIVE'",
                   "number": ["House_No"], "street": ["Road", "Rd_Type"], "unit": [], "postcode": ["ZIP"], "city": ["CITY"] },
                 { "id": "us/az/gila", "area": "04007", "layer": "https://…", "full": "SITE_ADDRESS" } ] }
```

- `area` is a five-digit county or two-digit state code. One entry per line, sorted by id.
- `full` replaces `number`, `street` and `unit` when number and street are read out of the same single column.
- Absent or empty means OpenAddresses does not say. `pid` may be absent; such a source is searched by coordinates only.

## Task 1: Converter

- [x] `openassessor-registry convert --openaddresses <clone>` writes `sources.json`. Reads JSON with the existing reader. Leaves out city sources, downloads and entries marked `skip`.
- [x] `openassessor-registry health` asks each layer for its details and prints counts by outcome, missing columns, and coverage by population. Writes nothing.
- [x] Delete `columns.rs`, `check.rs`, `draft.rs` and what only they use.

## Task 2: Library

- [x] `source.rs` holds only the two entry types above and the embedded list. Delete reviewed files, approval, terms, fingerprints and stored column lists.
- [x] Every record request sends `outFields=*`. Names, labels and types come from the answer's `fields`.
- [x] The searches, fallbacks and results in the spec.
- [x] `coverage(county)` and `state_coverage(state)` from the list alone.

## Task 3: Prove it

- [x] Health of every source.
- [x] Smoke test: 271 real addresses in 145 counties, by coordinates, by address, by both, and by the returned parcel number.
- [x] Report coverage, results by search, disagreements, and the largest gaps.
