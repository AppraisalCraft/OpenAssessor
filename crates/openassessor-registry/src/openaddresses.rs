//! Reads the parcel and address entries that OpenAddresses' contributors wrote. Its format is documented in its
//! `CONTRIBUTING.md` and `ATTRIBUTE_FUNCTIONS.md`.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::Path,
    process::Command,
};

use anyhow::{Context, ensure};
use openassessor::{
    http::{UrlUse, public_https_url},
    source::{AddressLayer, County, ParcelLayer, Sources, State, is_layer},
};
use serde::{Deserialize, de::DeserializeOwned};

#[derive(Debug, PartialEq)]
pub struct Population {
    pub fips: String,
    pub name: String,
    pub population: u64,
}

#[derive(Deserialize)]
struct SourceFile {
    #[serde(default)]
    coverage: Coverage,
    #[serde(default)]
    layers: Layers,
}

#[derive(Default, Deserialize)]
struct Coverage {
    #[serde(rename = "US Census", default)]
    census: Census,
    county: Option<String>,
}

#[derive(Default, Deserialize)]
struct Census {
    geoid: Option<String>,
    name: Option<String>,
}

#[derive(Default, Deserialize)]
struct Layers {
    #[serde(default)]
    parcels: Vec<Entry>,
    #[serde(default)]
    addresses: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    data: String,
    protocol: String,
    #[serde(default)]
    conform: Conform,
    website: Option<String>,
    #[serde(default)]
    skip: bool,
}

#[derive(Default, Deserialize)]
struct Conform {
    pid: Option<Attribute>,
    number: Option<Attribute>,
    street: Option<Attribute>,
    unit: Option<Attribute>,
    postcode: Option<Attribute>,
    city: Option<Attribute>,
    filter: Option<String>,
}

/// Where a value is: a column, columns joined with spaces, or a function.
#[derive(Deserialize)]
#[serde(untagged)]
enum Attribute {
    Column(String),
    Columns(Vec<String>),
    Function {
        function: String,
        field: Option<String>,
    },
    Other(serde::de::IgnoredAny),
}

impl Attribute {
    fn columns(&self) -> Vec<String> {
        match self {
            Self::Column(column) => vec![column.clone()],
            Self::Columns(columns) => columns.clone(),
            Self::Function { .. } | Self::Other(_) => Vec::new(),
        }
    }

    /// The one column that the function reads its part from.
    fn read_from(&self) -> Option<(&str, &str)> {
        match self {
            Self::Function { function, field } => Some((function, field.as_deref()?)),
            _ => None,
        }
    }
}

/// The live county and state entries of a clean clone at the commit the registry names.
pub fn convert(openaddresses: &Path, registry: &Path) -> anyhow::Result<Sources> {
    let commit = read(&registry.join("openaddresses.commit"))?;
    let head = git(openaddresses, &["rev-parse", "HEAD"])?;
    ensure!(
        head.trim() == commit.trim(),
        "the clone is at {}, not at {}",
        head.trim(),
        commit.trim()
    );
    ensure!(
        git(openaddresses, &["status", "--porcelain"])?.is_empty(),
        "the clone has local changes"
    );
    let listed = git(openaddresses, &["ls-files", "-z", "sources/us", "us-data"])?;
    let mut sources = read_sources(openaddresses, listed.split_terminator('\0'))?;
    sources.commit = commit.trim().to_owned();
    Ok(sources)
}

fn read_sources<'a>(root: &Path, paths: impl Iterator<Item = &'a str>) -> anyhow::Result<Sources> {
    let mut sources = Sources {
        states: states(root)?,
        ..Sources::default()
    };
    let fips_by_folder: HashMap<_, _> = sources
        .states
        .iter()
        .map(|state| (state.postal.to_lowercase(), state.fips.clone()))
        .collect();
    let mut counties = counties(root)?;
    for path in paths {
        let id = path.strip_prefix("sources/");
        let Some(id) = id.and_then(|path| path.strip_suffix(".json")) else {
            continue;
        };
        let file: SourceFile =
            serde_json::from_str(&read(&root.join(path))?).with_context(|| path.to_owned())?;
        let state = id
            .split('/')
            .nth(1)
            .and_then(|folder| fips_by_folder.get(folder));
        let Some(area) = area(id, state, &file.coverage) else {
            continue;
        };
        let publisher = file.coverage.census.name.or(file.coverage.county);
        if let (5, Some(name)) = (area.len(), &publisher) {
            // The table is from 2000. This adds the counties created since then that have a source.
            counties.entry(area.clone()).or_insert_with(|| name.clone());
        }
        for entry in file.layers.parcels.into_iter().filter(is_live) {
            let pid = entry.conform.pid.as_ref().map(Attribute::columns);
            sources.parcels.push(ParcelLayer {
                id: id.to_owned(),
                area: area.clone(),
                layer: entry.data,
                website: entry.website,
                publisher: publisher.clone(),
                pid: pid.and_then(|columns| columns.into_iter().next()),
            });
        }
        let addresses = file.layers.addresses.into_iter().filter(is_live);
        sources
            .addresses
            .extend(addresses.filter_map(|entry| address_layer(id, &area, entry)));
    }
    sources.counties = counties
        .into_iter()
        .map(|(fips, name)| County { fips, name })
        .collect();
    sources.parcels.sort_by(|a, b| a.id.cmp(&b.id));
    sources.addresses.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(sources)
}

/// A county's five digits or a state's two. Cities have seven and are left out.
fn area(id: &str, state: Option<&String>, coverage: &Coverage) -> Option<String> {
    if id.ends_with("/statewide") {
        return state.cloned();
    }
    let geoid = coverage.census.geoid.as_ref()?;
    (geoid.len() == 5 && geoid.starts_with(state?.as_str())).then(|| geoid.clone())
}

fn is_live(entry: &Entry) -> bool {
    entry.protocol == "ESRI"
        && !entry.skip
        && public_https_url(&entry.data, UrlUse::Endpoint).is_ok()
        && is_layer(&entry.data)
}

/// `None` when the number or street needs a function that is not supported.
fn address_layer(id: &str, area: &str, entry: Entry) -> Option<AddressLayer> {
    let conform = &entry.conform;
    let columns = |attribute: &Option<Attribute>| {
        attribute
            .as_ref()
            .map(Attribute::columns)
            .unwrap_or_default()
    };
    let (number, street) = (conform.number.as_ref()?, conform.street.as_ref()?);
    let full = match (number.read_from(), street.read_from()) {
        // By its definition, this one takes the street from a whole address.
        (_, Some(("postfixed_street", field))) => Some(field.to_owned()),
        (Some((_, number)), Some((_, street))) if number == street => Some(street.to_owned()),
        _ => None,
    };
    let (number, street) = match full {
        Some(_) => (Vec::new(), Vec::new()),
        None => (number.columns(), street.columns()),
    };
    if full.is_none() && (number.is_empty() || street.is_empty()) {
        return None;
    }
    Some(AddressLayer {
        id: id.to_owned(),
        area: area.to_owned(),
        full,
        number,
        street,
        unit: columns(&conform.unit),
        postcode: columns(&conform.postcode),
        city: columns(&conform.city),
        filter: entry.conform.filter,
        layer: entry.data,
    })
}

fn git(folder: &Path, args: &[&str]) -> anyhow::Result<String> {
    // A git hook sets these, and they would point the command at another repository.
    let output = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(folder)
        .args(args)
        .output()
        .context("git did not start")?;
    ensure!(
        output.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn read(path: &Path) -> anyhow::Result<String> {
    fs::read_to_string(path).with_context(|| path.display().to_string())
}

/// OpenAddresses' tables join a state's postal code to its FIPS code through the state's name.
fn states(root: &Path) -> anyhow::Result<Vec<State>> {
    #[derive(Deserialize)]
    struct Code {
        #[serde(rename = "State")]
        name: String,
        #[serde(rename = "Postal Code")]
        postal: String,
    }
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "State FIPS")]
        fips: String,
        #[serde(rename = "Name")]
        name: String,
    }
    let codes: Vec<Code> = rows(&read(&root.join("us-data/codes.txt"))?, b'\t')?;
    let states: Vec<Row> = rows(&read(&root.join("us-data/states.txt"))?, b'\t')?;
    let fips: HashMap<_, _> = states.into_iter().map(|s| (s.name, s.fips)).collect();
    let states = codes.into_iter().filter_map(|code| {
        Some(State {
            fips: fips.get(&code.name)?.clone(),
            postal: code.postal,
            name: code.name,
        })
    });
    Ok(states.collect())
}

/// County names by code.
fn counties(root: &Path) -> anyhow::Result<BTreeMap<String, String>> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "State FIPS")]
        state: String,
        #[serde(rename = "County FIPS")]
        county: String,
        #[serde(rename = "Name")]
        name: String,
    }
    let rows: Vec<Row> = rows(&read_latin1(&root.join("us-data/counties.txt"))?, b'\t')?;
    let counties = rows
        .into_iter()
        .map(|row| (row.state + &row.county, row.name));
    Ok(counties.collect())
}

/// Census files are in Latin-1, where every byte is the code point of its character.
fn read_latin1(path: &Path) -> anyhow::Result<String> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    Ok(bytes.into_iter().map(char::from).collect())
}

fn rows<T: DeserializeOwned>(text: &str, delimiter: u8) -> anyhow::Result<Vec<T>> {
    Ok(csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .from_reader(text.as_bytes())
        .deserialize()
        .collect::<Result<_, _>>()?)
}

/// The counties in the Census Bureau's population file, largest first.
pub fn population(population_csv: &Path) -> anyhow::Result<Vec<Population>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "UPPERCASE")]
    struct Row {
        sumlev: String,
        state: String,
        county: String,
        stname: String,
        ctyname: String,
        popestimate2025: u64,
    }
    let rows: Vec<Row> = rows(&read_latin1(population_csv)?, b',')?;
    let mut counties: Vec<Population> = rows
        .into_iter()
        .filter(|row| row.sumlev == "050")
        .map(|row| Population {
            fips: row.state + &row.county,
            name: format!("{}, {}", row.ctyname, row.stname),
            population: row.popestimate2025,
        })
        .collect();
    counties.sort_by(|a, b| {
        let by_size = b.population.cmp(&a.population);
        by_size.then_with(|| a.fips.cmp(&b.fips))
    });
    Ok(counties)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATEWIDE: &str = r#"{ "layers": { "parcels": [
        { "name": "state", "protocol": "ESRI", "conform": { "pid": "SBL" },
          "data": "https://gis.example.gov/arcgis/rest/services/state/MapServer/1" } ] } }"#;

    /// A clone with one county file and a statewide one, for the made-up state ZZ with code 99.
    fn converted(geoid: &str, layers: &str) -> Sources {
        let temp = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = temp.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("us-data/codes.txt", "State\tPostal Code\nZetta\tZZ\n");
        write("us-data/states.txt", "State FIPS\tName\n99\tZetta\n");
        let table = "State FIPS\tCounty FIPS\tName\n99\t003\tBeta County\n";
        write("us-data/counties.txt", table);
        let census = format!(r#""US Census": {{ "geoid": "{geoid}", "name": "Alpha County" }}"#);
        let county = format!(r#"{{ "coverage": {{ {census} }}, "layers": {layers} }}"#);
        write("sources/us/zz/alpha.json", &county);
        write("sources/us/zz/statewide.json", STATEWIDE);
        let paths = [
            "sources/us/zz/statewide.json",
            "us-data/codes.txt",
            "sources/us/zz/alpha.json",
        ];
        read_sources(temp.path(), paths.into_iter()).unwrap()
    }

    fn address(conform: &str) -> Option<AddressLayer> {
        let layers = format!(
            r#"{{ "addresses": [ {{ "name": "county", "protocol": "ESRI", "conform": {conform},
                "data": "https://gis.example.gov/arcgis/rest/services/a/MapServer/0" }} ] }}"#
        );
        converted("99001", &layers).addresses.pop()
    }

    #[test]
    fn parcel_entries() {
        let entry = |more: &str, data: &str| {
            format!(
                r#"{{ "name": "county", "conform": {{ "pid": "PIN" }}, {more}, "data": "{data}" }}"#
            )
        };
        let live = "https://gis.example.gov/arcgis/rest/services/a/MapServer/0";
        let layers = format!(
            r#"{{ "parcels": [ {}, {}, {}, {} ] }}"#,
            entry(
                r#""protocol": "ESRI", "website": "https://example.gov/data""#,
                live
            ),
            entry(r#""protocol": "http""#, "https://example.gov/parcels.zip"),
            entry(r#""protocol": "ESRI", "skip": true"#, live),
            entry(r#""protocol": "ESRI""#, "https://example.gov/not-a-layer"),
        );
        let parcels = converted("99001", &layers).parcels;
        let county = ParcelLayer {
            id: "us/zz/alpha".to_owned(),
            area: "99001".to_owned(),
            layer: live.to_owned(),
            website: Some("https://example.gov/data".to_owned()),
            publisher: Some("Alpha County".to_owned()),
            pid: Some("PIN".to_owned()),
        };
        assert_eq!(parcels.len(), 2);
        assert_eq!(parcels[0], county);
        assert_eq!(
            (&*parcels[1].area, parcels[1].pid.as_deref()),
            ("99", Some("SBL"))
        );

        // A city, and a county of another state.
        for geoid in ["9900001", "98001"] {
            assert_eq!(converted(geoid, &layers).parcels.len(), 1, "{geoid}");
        }
    }

    #[test]
    fn names_of_counties_and_states() {
        let sources = converted("99001", "{}");
        let county = |fips: &str, name: &str| County {
            fips: fips.to_owned(),
            name: name.to_owned(),
        };
        let expected = [
            county("99001", "Alpha County"),
            county("99003", "Beta County"),
        ];
        assert_eq!(sources.counties, expected);
        assert_eq!(sources.find_county("beta, zetta").unwrap(), "99003");
    }

    #[test]
    fn a_computed_parcel_number_is_left_open() {
        let layers = r#"{ "parcels": [ { "protocol": "ESRI",
            "data": "https://gis.example.gov/arcgis/rest/services/a/MapServer/0",
            "conform": { "pid": { "function": "regexp", "field": "PIN", "pattern": "^(.*)$" } } } ] }"#;
        assert_eq!(converted("99001", layers).parcels[0].pid, None);
    }

    #[test]
    fn address_columns() {
        let layer = address(
            r#"{ "number": "NUM", "street": ["DIR", "NAME"], "unit": "APT", "postcode": "ZIP",
                 "city": { "function": "constant", "value": "Alpha" }, "filter": "LIVE = 1" }"#,
        )
        .unwrap();
        assert_eq!((layer.full, layer.number), (None, vec!["NUM".to_owned()]));
        assert_eq!(layer.street, ["DIR", "NAME"]);
        assert_eq!(
            (layer.unit, layer.postcode),
            (vec!["APT".to_owned()], vec!["ZIP".to_owned()])
        );
        assert!(layer.city.is_empty());
        assert_eq!(layer.filter.as_deref(), Some("LIVE = 1"));
    }

    #[test]
    fn number_and_street_in_one_column() {
        let from = |function: &str, field: &str| {
            format!(r#"{{ "function": "{function}", "field": "{field}", "pattern": "^(.*)$" }}"#)
        };
        for (number, street, full) in [
            (
                from("prefixed_number", "SITE"),
                from("postfixed_street", "SITE"),
                Some("SITE"),
            ),
            (from("regexp", "SITE"), from("regexp", "SITE"), Some("SITE")),
            (
                r#""NUM""#.to_owned(),
                from("postfixed_street", "SITE"),
                Some("SITE"),
            ),
            (from("regexp", "SITE"), from("regexp", "OTHER"), None),
            (
                r#""NUM""#.to_owned(),
                r#"{ "function": "chain", "functions": [] }"#.to_owned(),
                None,
            ),
        ] {
            let layer = address(&format!(r#"{{ "number": {number}, "street": {street} }}"#));
            let found = layer.and_then(|layer| layer.full);
            assert_eq!(found.as_deref(), full, "{number} {street}");
        }
    }
}
