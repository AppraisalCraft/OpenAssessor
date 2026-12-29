// Each test file uses only part of this module.
#![allow(dead_code)]

use std::ops::RangeInclusive;

use openassessor::{http::HttpOptions, source::Sources};
use serde_json::{Value, json};

pub fn test_options() -> HttpOptions {
    HttpOptions {
        check_urls: false,
        ..HttpOptions::default()
    }
}

/// The example list, asking the mock server instead of the county and the state.
pub fn example_sources(mock_url: &str) -> Sources {
    let mut sources: Sources =
        serde_json::from_str(include_str!("../fixtures/sources.json")).unwrap();
    let parcels = sources.parcels.iter_mut().map(|layer| &mut layer.layer);
    let addresses = sources.addresses.iter_mut().map(|layer| &mut layer.layer);
    for layer in parcels.chain(addresses) {
        layer.insert_str(0, mock_url);
    }
    sources
}

/// A query answer holding these features, in degrees.
pub fn answer(features: Vec<Value>) -> Value {
    json!({
        "spatialReference": { "wkid": 4326, "latestWkid": 4326 },
        "fields": example_fields(),
        "features": features,
    })
}

pub fn example_fields() -> Value {
    let text = |name: &str| json!({ "name": name, "type": "esriFieldTypeString", "alias": name });
    let codes = json!([{ "code": "R", "name": "Residential" }]);
    json!([
        text("PIN"),
        text("SITUS_ADDR"),
        text("UNIT"),
        text("SITUS_CITY"),
        text("SITUS_ZIP"),
        { "name": "TOT_ASSD", "type": "esriFieldTypeDouble", "alias": "Total Assessed Value" },
        { "name": "USE_CD", "type": "esriFieldTypeString", "alias": "Use Code",
          "domain": { "type": "codedValue", "codedValues": codes } },
    ])
}

/// A JSON feature with every example column and one closed square ring; `square` is (longitudes, latitudes).
pub fn feature(
    pin: &str,
    address: &str,
    unit: Option<&str>,
    square: (RangeInclusive<f64>, RangeInclusive<f64>),
) -> Value {
    let (west, east) = square.0.into_inner();
    let (south, north) = square.1.into_inner();
    json!({
        "attributes": {
            "PIN": pin,
            "SITUS_ADDR": address,
            "UNIT": unit,
            "SITUS_CITY": "EXAMPLE",
            "SITUS_ZIP": "         0",
            "TOT_ASSD": 95690.5,
            "USE_CD": "R",
        },
        "geometry": {
            "rings": [[[west, south], [west, north], [east, north], [east, south], [west, south]]],
        },
    })
}
