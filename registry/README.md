# Source list

The source list is converted from [OpenAddresses](https://github.com/openaddresses/openaddresses), whose source files are in
the public domain (CC0). Fix a wrong or missing entry there. Run both commands from the project root.

**Update the list.** Only maintainers need this: the list, `crates/openassessor/sources.json`, comes with the project.
Clone OpenAddresses outside this project and check out the commit in `openaddresses.commit`.
For a newer version, change that line first.

```sh
cargo run -p openassessor-registry -- convert --openaddresses <clone>
```

**Check the servers.** This prints which ones answer and how many people they cover. It changes nothing.

```sh
cargo run -p openassessor-registry -- health --population <csv>
```

`<csv>` is the Census Bureau's
[county population file](https://www2.census.gov/programs-surveys/popest/datasets/2020-2025/counties/totals/co-est2025-alldata.csv).
To use a proxy, set `OPENASSESSOR_PROXY`.
