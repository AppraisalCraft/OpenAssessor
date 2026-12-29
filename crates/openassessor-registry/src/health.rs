//! Asks every listed layer for its details and says which answer. It asks for no record and changes nothing.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write,
    sync::Arc,
};

use openassessor::{
    arcgis::ArcgisClient,
    http::HttpOptions,
    source::{AddressLayer, Sources},
};
use tokio::{sync::Semaphore, task::JoinSet};
use url::Url;

use crate::openaddresses::Population;

const AT_ONCE: usize = 40;
const LARGEST_LISTED: usize = 40;

/// Upper-case column names of a layer, or why it did not answer.
type Answer = Result<BTreeSet<String>, String>;

pub async fn ask(
    sources: &Sources,
    options: HttpOptions,
) -> anyhow::Result<HashMap<String, Answer>> {
    let parcels = sources.parcels.iter().map(|entry| &entry.layer);
    let addresses = sources.addresses.iter().map(|entry| &entry.layer);
    let layers: BTreeSet<String> = parcels.chain(addresses).cloned().collect();

    // One client, so its limit for each server holds for the whole run.
    let client = Arc::new(ArcgisClient::new(options)?);
    let limit = Arc::new(Semaphore::new(AT_ONCE));
    let mut running = JoinSet::new();
    for layer in layers {
        let (client, limit) = (client.clone(), limit.clone());
        running.spawn(async move {
            let _permit = limit.acquire_owned().await;
            let answer = match Url::parse(&layer) {
                Ok(url) => client.layer_info(&url).await.map_err(|e| e.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let names = |field: openassessor::arcgis::LayerField| field.name.to_uppercase();
            (
                layer,
                answer.map(|info| info.fields.into_iter().map(names).collect()),
            )
        });
    }
    Ok(running.join_all().await.into_iter().collect())
}

fn state_of(answer: Option<&Answer>, columns: &[&String]) -> String {
    match answer {
        Some(Ok(names)) => {
            let missing = columns.iter().any(|c| !names.contains(&c.to_uppercase()));
            if missing {
                "a named column is gone"
            } else {
                "answers"
            }
            .to_owned()
        }
        Some(Err(reason)) => reason.clone(),
        None => "not asked".to_owned(),
    }
}

fn named(layer: &AddressLayer) -> Vec<&String> {
    let parts = layer.number.iter().chain(&layer.street);
    parts.chain(&layer.full).collect()
}

pub fn report(
    sources: &Sources,
    answers: &HashMap<String, Answer>,
    counties: &[Population],
) -> String {
    let parcels: Vec<_> = sources
        .parcels
        .iter()
        .map(|p| {
            let columns: Vec<_> = p.pid.iter().collect();
            (&p.area, &p.id, state_of(answers.get(&p.layer), &columns))
        })
        .collect();
    let addresses: Vec<_> = sources
        .addresses
        .iter()
        .map(|a| (&a.area, &a.id, state_of(answers.get(&a.layer), &named(a))))
        .collect();

    let mut text = String::new();
    for (title, entries) in [("Parcel layers", &parcels), ("Address layers", &addresses)] {
        let mut states: BTreeMap<&String, usize> = BTreeMap::new();
        for (_, _, state) in entries {
            *states.entry(state).or_default() += 1;
        }
        let _ = writeln!(text, "{title}: {}", entries.len());
        for (state, count) in states {
            let _ = writeln!(text, "{count}\t{state}");
        }
        text.push('\n');
    }

    let population: u64 = counties.iter().map(|county| county.population).sum();
    let covers =
        |area: &str, fips: &str| fips == area || (area.len() == 2 && fips.starts_with(area));
    let mut line = |name: &str, covered: &dyn Fn(&str) -> bool| {
        let reached = counties.iter().filter(|county| covered(&county.fips));
        let (count, people) = reached.fold((0, 0), |(n, sum), c| (n + 1, sum + c.population));
        // Tenths of a percent.
        let share = (people * 1000).checked_div(population).unwrap_or_default();
        let _ = writeln!(
            text,
            "{name}: {count} counties, {}.{}% of the population",
            share / 10,
            share % 10
        );
    };
    let parcel = |fips: &str, now: bool| {
        parcels
            .iter()
            .any(|(area, _, state)| covers(area, fips) && (!now || !is_down(state)))
    };
    let address = |fips: &str, now: bool| {
        addresses
            .iter()
            .any(|(area, _, state)| covers(area, fips) && (!now || state == "answers"))
    };
    line("Listed", &|fips| parcel(fips, false));
    line("Listed with an address search", &|fips| {
        parcel(fips, false) && address(fips, false)
    });
    line("Answering now", &|fips| parcel(fips, true));
    line("Answering now with an address search", &|fips| {
        parcel(fips, true) && address(fips, true)
    });

    text += "\nLargest counties whose parcel layer does not answer or is not listed\n";
    let quiet = counties.iter().filter(|county| !parcel(&county.fips, true));
    for county in quiet.take(LARGEST_LISTED) {
        let reasons = parcels
            .iter()
            .filter(|(area, ..)| covers(area, &county.fips));
        let reasons: Vec<_> = reasons
            .map(|(_, id, state)| format!("{id}: {state}"))
            .collect();
        let reasons = if reasons.is_empty() {
            "not listed".to_owned()
        } else {
            reasons.join("; ")
        };
        let _ = writeln!(text, "{}\t{}\t{reasons}", county.fips, county.name);
    }
    text
}

/// A layer without its parcel number column still answers for a point.
fn is_down(state: &str) -> bool {
    !["answers", "a named column is gone"].contains(&state)
}

#[cfg(test)]
mod tests {
    use openassessor::source::ParcelLayer;

    use super::*;

    #[test]
    fn report_counts_layers_and_people() {
        let parcel = |id: &str, area: &str, pid: &str| ParcelLayer {
            id: id.to_owned(),
            area: area.to_owned(),
            layer: format!("https://example.gov/{id}"),
            website: None,
            publisher: None,
            pid: Some(pid.to_owned()),
        };
        let sources = Sources {
            parcels: vec![
                parcel("us/zz/alpha", "99001", "pin"),
                parcel("us/zz/beta", "99003", "GONE"),
                parcel("us/yy/statewide", "98", "PIN"),
            ],
            addresses: Vec::new(),
            ..Sources::default()
        };
        let columns = || Ok(BTreeSet::from(["PIN".to_owned()]));
        let answers = HashMap::from([
            (sources.parcels[0].layer.clone(), columns()),
            (sources.parcels[1].layer.clone(), columns()),
            (sources.parcels[2].layer.clone(), Err("timeout".to_owned())),
        ]);
        let counties = [
            ("98001", 500),
            ("99001", 300),
            ("99003", 100),
            ("97001", 100),
        ];
        let counties = counties.map(|(fips, population)| Population {
            fips: fips.to_owned(),
            name: format!("County {fips}"),
            population,
        });
        let text = report(&sources, &answers, &counties);
        for line in [
            "1\tanswers",
            "1\ta named column is gone",
            "1\ttimeout",
            "Listed: 3 counties, 90.0% of the population",
            "Answering now: 2 counties, 40.0% of the population",
            "98001\tCounty 98001\tus/yy/statewide: timeout",
            "97001\tCounty 97001\tnot listed",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
    }
}
