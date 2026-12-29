# OpenAssessor design

Date: 2026-12-29. Replaces the earlier version of the same date.

## What it is

A Rust library that takes a US property's county plus its coordinates, parcel number or address, asks the official county or
state map server, and returns the record exactly as published. It stores nothing.

## Decided by the owner

- **OpenAddresses is the source of truth.** We use the servers and columns its contributors recorded, in its own format. We do
  not guess columns from names or values, write rules for single counties, or switch a source off.
- Every published column is returned as is, owner names included. Nothing is filtered, renamed or interpreted.
- Every answer that used a source links to the page where the data was found.
- Live requests only. Geocoding is done by the caller and is not in the library.
- A standard proxy setting is optional. Open source; the license is MIT. Elfelt's server list comes later.

## What OpenAddresses gives us

Its format is documented in its `CONTRIBUTING.md`, `ATTRIBUTE_FUNCTIONS.md` and `schema/source_schema_v2.json`. All its live
sources are ArcGIS layers, so one request format serves them all.

| Entry                | What we take                                                                    |
| -------------------- | ------------------------------------------------------------------------------- |
| `coverage`           | the county or state, by Census code                                             |
| `layers.parcels[]`   | server, website, and `conform.pid`, the parcel number column                    |
| `layers.addresses[]` | server, `conform.number`, `street`, `unit`, `postcode` and `city`, and `filter` |

An address entry is either the parcel layer itself or a separate layer of address points.

A `conform` value is a column, a list of columns joined with spaces, or a function. We support a column, a list, and the
functions that read a number, street or unit out of one column (`prefixed_number`, `postfixed_street`, `postfixed_unit`,
`regexp`). An entry that uses another function for its number or street is left out of address search.

## Searching

The county is always required: it picks the server. It is given as a name with its state ("Henry County, GA") or as the
five-digit Census code. Names come from OpenAddresses' own county table.

| Search by               | How                                                                                                                                                       |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Coordinates             | The parcel containing the point. Needs no column names, so it works for every source                                                                      |
| Parcel number           | The layer's `pid` column. Tried as typed, then without punctuation                                                                                        |
| Address                 | The address entry's own columns. If that is a separate layer, the parcel containing the address point is returned: two requests                           |
| Coordinates and address | Estimated coordinates: by address, then by coordinates. Rooftop coordinates: the other way round. Coordinates also choose between several address matches |

- A county's own source is asked first, then its state's. The next one is asked when a source is down or has no match.
- Estimated coordinates often fall in the street or on the neighbor's lot, so an address goes first when there is one. In the
  first live test, 76 of 271 such points hit no parcel, and 64 of those had one within 40 meters.
- Several matching parcels are returned as a list, never narrowed by guessing.
- Each answer says how it matched: parcel number, address, point and address, or point only.
- Results: found, not covered, no match, ambiguous, unconfirmed, source unavailable (with the reason), source changed (a
  column that OpenAddresses names is gone). A server that is down is never reported as no match.
- Addresses are compared with the standard postal abbreviations (Street = ST, North = N). These are the same everywhere.
- 8 seconds in total, at most two requests at once per server, no retries after a refusal.

## The source list

One generated file, `crates/openassessor/sources.json`, holds the entries above, and the names of all counties and states. A small tool
converts it from an OpenAddresses clone at the commit in `registry/openaddresses.commit`. It is embedded when the library is
built. Updating means changing the commit and running the tool. The file is kept in the project, so that an install from
Git covers the same counties as a release.

A health report asks each server for its layer details and prints which answer and whether the named columns still exist. It
changes nothing: a server that is down stays on the list. Wrong entries are fixed upstream in OpenAddresses.

## REST API, MCP and command line (stage 2)

This is how most people will use OpenAssessor. Each tool is defined once and served all three ways, as in CompLocker (`axum`,
`rmcp`). Read-only. Local MCP needs no token; HTTP does. Details: `docs/superpowers/plans/2026-12-29-openassessor-stage-2.md`.

| Tool              | Purpose                                                                                                                         |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `lookup_property` | A county plus coordinates, a parcel number, an address, or coordinates and an address                                           |
| `check_coverage`  | Whether a county is covered, which searches it supports and its source page. With a state: all its counties. Contacts no server |
| `list_layers`     | The services on the county's server, or the layers and fields of one service                                                    |
| `query_layer`     | The rows of one of those layers where a field has a value                                                                       |
| `describe_schema` | Tools and version                                                                                                               |

### More than the parcel layer

OpenAddresses names one parcel layer for each county, and it often lacks the assessor's details. Of 763 layers read, 68% had an
owner, 43% a value and 18% a year built. Every ArcGIS server has a standard index of its services, layers and fields, but
nothing standard says what they mean. So the library lists them and the caller, usually an AI, chooses.

- Only the server of the county's first parcel layer is asked. The caller names a service, never an address.
- A query is one field equal to one value, at most 25 rows. 20 seconds in total.
- Long lists are cut and say so. Median 31 services per server, at most 6,883. A server can close its index.

## Later

- Send missing and outdated sources to OpenAddresses. First: Henry County, GA (13151), parcels at
  `https://arcgis.co.henry.ga.us/server/rest/services/Parcels/MapServer/12`, parcel number in `PARCEL_NO`. Also check Carroll
  County, GA (13045), whose listed parcel layer answered "Invalid URL" on 2026-12-29.
- A weekly GitHub job that reads the newest OpenAddresses commit, regenerates the list and opens a pull request.
- Download-only sources: OpenAddresses lists 113 US parcel sources as files, seven of them statewide (AR, CO, MT, NC, NJ, VA,
  WI). They could add up to 446 counties, about 13% of the population. First check whether the publisher also runs a server.
- Elfelt's list, with his permission. City sources. What each county's fields mean.
