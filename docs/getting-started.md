# Use OpenAssessor with your AI agent

After [installing OpenAssessor](../README.md#installation), add it to your agent. There is nothing else to set up.

## Connect your agent

Run the line for your agent, then start a new session:

| Agent       | Command                                           |
| ----------- | ------------------------------------------------- |
| Claude Code | `claude mcp add openassessor -- openassessor mcp` |
| Codex (GPT) | `codex mcp add openassessor -- openassessor mcp`  |
| Grok        | `grok mcp add openassessor -- openassessor mcp`   |
| Antigravity | `agy mcp add openassessor -- openassessor mcp`    |

In other agents, add a local MCP server in the settings. Choose **stdio** if asked for a transport.

| Setting   | Value          |
| --------- | -------------- |
| Name      | `OpenAssessor` |
| Command   | `openassessor` |
| Arguments | `mcp`          |

For **Cursor** (editor and CLI), put this in `~/.cursor/mcp.json`, next to any servers already there. Other agents that take a
JSON configuration use the same form:

```json
{
  "mcpServers": {
    "OpenAssessor": {
      "command": "openassessor",
      "args": ["mcp"]
    }
  }
}
```

If the agent can't find the command, run `command -v openassessor` in Terminal or `(Get-Command openassessor).Source` in
PowerShell, and use the full path it prints.

## Tools

| Tool              | Use it to                                                                   |
| ----------------- | --------------------------------------------------------------------------- |
| `lookup_property` | Look up one property                                                        |
| `check_coverage`  | See whether a county is covered and how it can be searched, or list a state |
| `list_layers`     | See what else the county's map server publishes                             |
| `query_layer`     | Get a property's rows from one of those layers                              |
| `describe_schema` | See the version and the tools                                               |

A lookup needs the county, as "Fulton County, GA" or its five-digit Census code, and one of these:

- `house_number` and `street`, with `city` or `zip` if you have them
- `latitude` and `longitude`
- `parcel_number`

Send the address and the coordinates together when you have both. OpenAssessor does not look up coordinates for you.

### When a detail is missing

Many counties keep owner, value, sales or year built in a separate layer. OpenAssessor tells your agent to look there when
the property's record lacks what you asked for. You can ask in plain words:

> When was 700 NW Bond St in Bend, Deschutes County, Oregon built, and what is its assessed value?

These are the calls behind the answer, with their arguments:

1. `lookup_property` finds the parcel number, `171232CA06100`, but no value or year.

   ```json
   {"county": "Deschutes County, OR", "house_number": "700", "street": "NW Bond St"}
   ```

2. `list_layers` shows the services on the county's server. One is `Taxlots/FeatureServer`.

   ```json
   {"county": "Deschutes County, OR"}
   ```

3. `list_layers` with that service shows its layers and fields. Layer 6 has `YEAR_BUILT` and layer 7 has `AV_Total`, the
   assessed value. In a long list, `contains` keeps only the names with that text.

   ```json
   {"county": "Deschutes County, OR", "service": "Taxlots/FeatureServer"}
   ```

4. `query_layer` gets the property's rows from layer 7. The same call with layer 6 and `TAXLOT` gets the year built.

   ```json
   {"county": "Deschutes County, OR", "service": "Taxlots/FeatureServer", "layer": 7, "field": "Taxlot", "value": "171232CA06100"}
   ```

   ```json
   {"Taxlot": "171232CA06100", "RMV_Land": 3224010, "RMV_Impr": 6723280, "RMV_Total": 9947290, "AV_Total": 3067180}
   ```

Every county names its services and fields differently. Old copies stay online, so check the layer's name and date. Large
numbers in date fields are milliseconds since 1970. Some counties publish these details only on a website.

## Read the reply

| `status`             | Meaning                                                     |
| -------------------- | ----------------------------------------------------------- |
| `found`              | The record, in `fields`, and the page to cite, in `source`  |
| `no_match`           | The server answered and has no such property                |
| `ambiguous`          | Several parcels fit. Add a unit, city or ZIP code           |
| `unconfirmed`        | A parcel fits, but something about it differs or is missing |
| `not_covered`        | No source is listed for the county                          |
| `source_unavailable` | The server is down, slow or refused. Try again later        |
| `source_changed`     | The county renamed a column that the search needs           |

Check `matched_by` before you rely on a record. `point_only` means that only the coordinates matched. If they were estimated
from a street address, the parcel can be a neighbor's.

## REST API

Set `OPENASSESSOR_TOKEN` to a long random secret and start the server. It accepts requests from this computer only.

```sh
openassessor serve
```

MCP is at `http://127.0.0.1:7979/mcp` and REST at `/v1`. In another terminal with the same token:

```sh
curl -sS -H "Authorization: Bearer $OPENASSESSOR_TOKEN" -H 'Content-Type: application/json' \
  -d '{"county":"Fulton County, GA","house_number":"141","street":"Pryor St SW"}' \
  http://127.0.0.1:7979/v1/lookup_property
curl -sS -H "Authorization: Bearer $OPENASSESSOR_TOKEN" 'http://127.0.0.1:7979/v1/check_coverage?state=GA'
curl -sS -H "Authorization: Bearer $OPENASSESSOR_TOKEN" \
  'http://127.0.0.1:7979/v1/list_layers?county=41017&service=Taxlots/FeatureServer'
curl -sS -H "Authorization: Bearer $OPENASSESSOR_TOKEN" -H 'Content-Type: application/json' \
  -d '{"county":"41017","service":"Taxlots/FeatureServer","layer":7,"field":"Taxlot","value":"171232CA06100"}' \
  http://127.0.0.1:7979/v1/query_layer
curl -sS -H "Authorization: Bearer $OPENASSESSOR_TOKEN" http://127.0.0.1:7979/v1/openapi.json
```

`lookup_property` and `query_layer` take JSON with POST. The others take their arguments in the address with GET. `41017` is
the Census code for Deschutes County.

## Command line

```sh
openassessor call lookup_property --arguments '{"county":"Fulton County, GA","house_number":"141","street":"Pryor St SW"}'
```

## Use it in Rust

```rust
use openassessor::{Lookup, LookupRequest, LookupResult};

let assessor = Lookup::with_embedded_sources(None)?;
let request = LookupRequest {
    county: "Fulton County, GA".into(),
    house_number: Some("141".into()),
    street: Some("Pryor St SW".into()),
    ..Default::default()
};

if let LookupResult::Found { source, fields, .. } = assessor.lookup(&request).await? {
    println!("{}", source.source_page);
    for field in fields {
        println!("{}: {}", field.name, field.value);
    }
}
```

## Proxy

To send requests through a proxy, set its address in `OPENASSESSOR_PROXY`. In Rust, pass it to `with_embedded_sources`.
