//! The servers and columns that OpenAddresses records, as written by the `convert` command.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::{Problem, ProblemCode};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParcelLayer {
    pub id: String,
    /// A five-digit county or two-digit state code.
    pub area: String,
    pub layer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    /// The parcel number column.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<String>,
}

/// Each part is a list of columns to join with spaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddressLayer {
    pub id: String,
    pub area: String,
    pub layer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    /// One column with the whole address, instead of `number` and `street`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub number: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub street: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unit: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub postcode: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub city: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct County {
    pub fips: String,
    /// As in "Henry County".
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub fips: String,
    pub postal: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sources {
    /// The OpenAddresses commit that the list was converted from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<State>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counties: Vec<County>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parcels: Vec<ParcelLayer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<AddressLayer>,
}

impl Sources {
    /// Panics on a broken list, so that it is never mistaken for missing coverage.
    pub fn embedded() -> &'static Sources {
        static SOURCES: LazyLock<Sources> = LazyLock::new(|| {
            let text = include_str!("../sources.json");
            serde_json::from_str(text).unwrap_or_else(|error| panic!("sources.json: {error}"))
        });
        &SOURCES
    }

    /// The code of a county given as a five-digit code or as a name with its state: "13151",
    /// "Henry County, GA" or "henry, georgia".
    pub fn find_county(&self, county: &str) -> Result<String, Problem> {
        let county = county.trim();
        if county.len() == 5 && county.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(county.to_owned());
        }
        let problem = |message: &str, hint: Option<String>| Problem {
            expected: Some(
                "a name with its state, such as \"Henry County, GA\", or a five-digit code".into(),
            ),
            received: Some(county.into()),
            hint,
            ..Problem::new(ProblemCode::InvalidValue, "county", message)
        };
        let Some((name, state)) = county.rsplit_once(',') else {
            return Err(problem("must name a county and its state", None));
        };
        let Some(state) = self.find_state(state) else {
            return Err(problem("has an unknown state", None));
        };
        let in_state = || {
            let counties = self.counties.iter();
            counties.filter(|county| county.fips.starts_with(&state.fips))
        };
        let wanted = plain(name);
        if let Some(county) = in_state().find(|county| plain(&county.name) == wanted) {
            return Ok(county.fips.clone());
        }
        // "Henry" for "Henry County".
        let short = |county: &&County| {
            let name = county.name.rsplit_once(' ');
            name.is_some_and(|(name, _)| plain(name) == wanted)
        };
        let found: Vec<&County> = in_state().filter(short).collect();
        match found[..] {
            [county] => Ok(county.fips.clone()),
            [] => Err(problem("is not a known county of that state", None)),
            _ => {
                let names: Vec<_> = found.iter().map(|county| county.name.as_str()).collect();
                let hint = format!("Send one of: {}", names.join(", "));
                Err(problem("fits several counties", Some(hint)))
            }
        }
    }

    /// A state given by its name, postal code or two-digit code.
    pub(crate) fn find_state(&self, state: &str) -> Option<&State> {
        let wanted = plain(state);
        let is_it = |s: &&State| {
            [&s.name, &s.postal, &s.fips]
                .iter()
                .any(|v| plain(v) == wanted)
        };
        self.states.iter().find(is_it)
    }

    /// As in "Henry County, GA".
    pub(crate) fn county_name(&self, fips: &str) -> Option<String> {
        let county = self.counties.iter().find(|county| county.fips == fips)?;
        let state = self.states.iter().find(|s| fips.starts_with(&s.fips))?;
        Some(format!("{}, {}", county.name, state.postal))
    }

    pub(crate) fn parcels_for(&self, area: &str) -> Vec<&ParcelLayer> {
        own_then_state(&self.parcels, area, |layer| &layer.area)
    }

    pub(crate) fn addresses_for(&self, area: &str) -> Vec<&AddressLayer> {
        own_then_state(&self.addresses, area, |layer| &layer.area)
    }
}

/// Letters and digits only, so that "St. Clair" and "st clair" are the same.
fn plain(text: &str) -> String {
    let kept = text.chars().filter(|c| c.is_alphanumeric());
    kept.flat_map(char::to_lowercase).collect()
}

/// Whether an address ends in a map server's layer number.
pub fn is_layer(endpoint: &str) -> bool {
    let mut parts = endpoint.rsplit('/');
    let number = parts.next().unwrap_or_default();
    !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && matches!(parts.next(), Some("MapServer" | "FeatureServer"))
}

fn own_then_state<'a, T>(layers: &'a [T], area: &str, of: impl Fn(&T) -> &str) -> Vec<&'a T> {
    let state = area.get(..2).filter(|state| *state != area);
    let mut found: Vec<&T> = layers.iter().filter(|layer| of(layer) == area).collect();
    found.extend(layers.iter().filter(|layer| Some(of(layer)) == state));
    found
}

impl AddressLayer {
    /// Without the others, an address can still be searched.
    pub(crate) fn needed_columns(&self) -> Vec<&str> {
        let columns = self.full.iter().chain(&self.number).chain(&self.street);
        columns.map(String::as_str).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_layers_come_before_the_state() {
        let sources: Sources =
            serde_json::from_str(include_str!("../tests/fixtures/sources.json")).unwrap();
        let ids = |area| -> Vec<&str> {
            let layers = sources.parcels_for(area);
            layers.iter().map(|layer| layer.id.as_str()).collect()
        };
        assert_eq!(ids("99001"), ["us/zz/example", "us/zz/statewide"]);
        assert_eq!(ids("99003"), ["us/zz/statewide"]);
        assert_eq!(ids("99"), ["us/zz/statewide"]);
        assert!(ids("98001").is_empty());
    }

    #[test]
    fn counties_by_code_or_name() {
        let sources: Sources =
            serde_json::from_str(include_str!("../tests/fixtures/sources.json")).unwrap();
        for (given, fips) in [
            ("99001", "99001"),
            // A code is never doubted, because the list may be older than the code.
            ("98765", "98765"),
            ("Example County, ZZ", "99001"),
            (" example , zetta ", "99001"),
            ("St Mary, ZZ", "99003"),
            ("Twin city, ZZ", "99007"),
        ] {
            assert_eq!(sources.find_county(given).as_deref(), Ok(fips), "{given}");
        }
        for (given, message) in [
            ("Example County", "must name a county and its state"),
            ("Example County, QQ", "has an unknown state"),
            ("Nowhere County, ZZ", "is not a known county of that state"),
            ("Twin, ZZ", "fits several counties"),
        ] {
            let problem = sources.find_county(given).unwrap_err();
            assert_eq!((&*problem.path, &*problem.message), ("county", message));
        }
        assert_eq!(
            sources.county_name("99003").as_deref(),
            Some("St. Mary Parish, ZZ")
        );
    }

    #[test]
    fn layer_addresses() {
        assert!(is_layer("https://gis.example.gov/x/MapServer/12"));
        for other in ["/x/MapServer", "/x/MapServer/", "/x/MapServer/1a", "/x/12"] {
            assert!(!is_layer(other), "{other}");
        }
    }

    #[test]
    fn the_embedded_list_is_readable() {
        assert!(!Sources::embedded().parcels.is_empty());
    }
}
