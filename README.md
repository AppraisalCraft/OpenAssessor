# <img src="docs/assets/openassessor.png" alt="" width="48" height="48" align="left"> OpenAssessor

> Look up official property records by address, coordinates or parcel ID

Give OpenAssessor a US property and get back the county or state's own record, exactly as published, with a link to the
source you can cite. It asks the official server each time and stores nothing.

It is a free, open source alternative to paid property data services such as ATTOM, Cotality and Regrid.

> **Status:** early development. Names may still change.

## Try it with your agent

> Look up 141 Pryor St SW, Atlanta, in Fulton County, Georgia. Show me the parcel number, the acreage and the owner, and link
> the source.

> Which counties in Georgia does OpenAssessor cover?

It works over MCP, a REST API, the command line or as a Rust library.

## Installation

You need [Rust](https://rustup.rs/), cmake and a C/C++ compiler. Run this in the
project folder:

```sh
cargo install --locked --path crates/openassessor-cli
openassessor --help
```

[Connect your AI agent](docs/getting-started.md).

## Coverage

| Search by   | Counties             | US population |
| ----------- | -------------------- | ------------- |
| Coordinates | about 1,540 of 3,144 | about 69%     |
| Address     | about 1,080          | about 52%     |

These are the counties with a listed source. Servers go down or refuse requests: in our last check, the ones that answered
covered about 51% of the population.

**Is your county missing?** The list comes from [OpenAddresses](https://github.com/openaddresses/openaddresses). If the
county has a public ArcGIS server with parcels, add it there by following their
[contributing guide](https://github.com/openaddresses/openaddresses/blob/master/CONTRIBUTING.md). Once it is accepted, we
pick it up with the next update of our list.

## Documentation

- [Getting started](docs/getting-started.md): agents, tools, REST API, command line and Rust
- [Source list](registry/README.md): where it comes from, how to update it and how to check the servers

## License

[MIT](LICENSE)
