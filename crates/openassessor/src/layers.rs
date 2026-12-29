//! What else a county's server publishes, and rows from any of its layers.
use std::{collections::BTreeMap, time::Duration};

use futures_util::{StreamExt, stream};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::time::{Instant, timeout_at};
use url::Url;

use crate::{
    InvalidRequest, Lookup, Problem, ProblemCode, Source, UnavailableReason,
    arcgis::{ArcgisError, LayerField, sql_text},
    lookup::{equals_number, field, named, text},
    source::ParcelLayer,
};

/// A server with many folders needs one request for each.
const TIMEOUT: Duration = Duration::from_secs(20);
const MOST_NAMES: usize = 500;
/// With more layers than this, their columns would flood an agent.
const MOST_WITH_FIELDS: usize = 25;
const MOST_ROWS: usize = 25;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LayersRequest {
    /// A name with its state, such as "Henry County, GA", or the five-digit Census code.
    pub county: String,
    /// One of the listed `services`, to see its layers and tables.
    pub service: Option<String>,
    /// Keeps services with this text in their name. With `service`, keeps layers with it in their
    /// name or in a field's name or label. Ignores case.
    pub contains: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LayersResult {
    Services {
        server_url: String,
        /// The service that `lookup_property` asks for this county.
        parcel_service: String,
        services: Vec<String>,
        /// There are more services: use `contains`.
        truncated: bool,
        /// Folders that did not answer in time or need a login.
        unread_folders: Vec<String>,
    },
    Layers {
        service_url: String,
        layers: Vec<Layer>,
        /// There are more layers: use `contains`.
        truncated: bool,
        /// Too many layers to show their fields: use `contains`.
        fields_left_out: bool,
    },
    NotCovered {
        county_fips: String,
    },
    SourceUnavailable {
        url: String,
        reason: UnavailableReason,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Layer {
    pub id: u32,
    pub name: String,
    /// As in "Feature Layer" or "Table".
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RowsRequest {
    /// A name with its state, such as "Henry County, GA", or the five-digit Census code.
    pub county: String,
    /// As `list_layers` shows it, such as "Property_and_Tax/FeatureServer".
    pub service: String,
    /// The layer's `id`.
    pub layer: u32,
    /// The field to search, such as the layer's parcel number.
    pub field: String,
    /// The whole value, exactly as the county writes it.
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RowsResult {
    Found {
        source: Source,
        layer_name: String,
        /// Every published column, unchanged.
        rows: Vec<Map<String, Value>>,
        /// The county's own meaning of the coded values in `rows`, by column.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        value_labels: BTreeMap<String, BTreeMap<String, String>>,
        /// There are more rows than these.
        truncated: bool,
    },
    NoMatch {
        source: Source,
        layer_name: String,
    },
    NotCovered {
        county_fips: String,
    },
    SourceUnavailable {
        source: Source,
        reason: UnavailableReason,
    },
}

impl Lookup {
    /// The services on the server that the county's parcels come from, or the layers of one of them.
    pub async fn layers(&self, request: &LayersRequest) -> Result<LayersResult, InvalidRequest> {
        let county_fips = self.sources.find_county(&request.county).map_err(one)?;
        let Some((server, parcel_service)) = self.server(&county_fips)? else {
            return Ok(LayersResult::NotCovered { county_fips });
        };
        let contains = request
            .contains
            .as_deref()
            .unwrap_or_default()
            .to_lowercase();
        let deadline = Instant::now() + TIMEOUT;
        let (url, answer) = match &request.service {
            None => {
                let asked = self.services(&server, parcel_service, &contains, deadline);
                (server.clone(), timeout_at(deadline, asked).await)
            }
            Some(service) => {
                let url = service_url(&server, service)?;
                let asked = self.layers_of(&url, &contains);
                (url.clone(), timeout_at(deadline, asked).await)
            }
        };
        let answer = answer.unwrap_or(Err(ArcgisError::Timeout));
        Ok(
            answer.unwrap_or_else(|error| LayersResult::SourceUnavailable {
                url: url.into(),
                reason: error.into(),
            }),
        )
    }

    /// The rows of one layer on that server whose field has this value.
    pub async fn rows(&self, request: &RowsRequest) -> Result<RowsResult, InvalidRequest> {
        let county_fips = self.sources.find_county(&request.county).map_err(one)?;
        let Some((server, _)) = self.server(&county_fips)? else {
            return Ok(RowsResult::NotCovered { county_fips });
        };
        let url = join(
            &service_url(&server, &request.service)?,
            &request.layer.to_string(),
        );
        let parcel = self.sources.parcels_for(&county_fips)[0];
        let publisher = parcel.publisher.as_ref();
        let mut source = Source::new(&parcel.id, url.as_str(), publisher, None);
        let unavailable = |source, error: ArcgisError| {
            Ok(RowsResult::SourceUnavailable {
                source,
                reason: error.into(),
            })
        };

        let deadline = Instant::now() + TIMEOUT;
        let info = timeout_at(deadline, self.client.layer_info(&url)).await;
        let info = match info.unwrap_or(Err(ArcgisError::Timeout)) {
            Ok(info) => info,
            Err(error) => return unavailable(source, error),
        };
        source.layer_edited_at = info.last_edit;
        let condition = condition(&info.fields, request).map_err(one)?;
        let asked = self.client.query(&url, &condition, &[], false);
        let answer = timeout_at(deadline, asked).await;
        let answer = match answer.unwrap_or(Err(ArcgisError::Timeout)) {
            Ok(answer) => answer,
            Err(error) => return unavailable(source, error),
        };
        source.retrieved_at = jiff::Timestamp::now();
        let layer_name = info.name;
        if answer.features.is_empty() {
            return Ok(RowsResult::NoMatch { source, layer_name });
        }
        let truncated = answer.truncated || answer.features.len() > MOST_ROWS;
        let features = answer.features.into_iter().take(MOST_ROWS);
        let rows: Vec<_> = features.map(|feature| feature.attributes).collect();
        Ok(RowsResult::Found {
            source,
            layer_name,
            value_labels: value_labels(&rows, &info.fields),
            rows,
            truncated,
        })
    }

    /// The server's `rest/services` address and the service of the county's first parcel layer.
    fn server(&self, county_fips: &str) -> Result<Option<(Url, String)>, InvalidRequest> {
        let parcels = self.sources.parcels_for(county_fips);
        let Some(parcel) = parcels.first() else {
            return Ok(None);
        };
        split(parcel).map(Some).ok_or_else(|| {
            let message = "the county's source has no list of services";
            one(Problem::new(ProblemCode::InvalidValue, "county", message))
        })
    }

    async fn services(
        &self,
        server: &Url,
        parcel_service: String,
        contains: &str,
        deadline: Instant,
    ) -> Result<LayersResult, ArcgisError> {
        let index = self.client.services(server).await?;
        let (mut services, mut unread_folders) = (index.services, Vec::new());
        // Leaves time to answer with the folders that were read.
        let deadline = deadline - Duration::from_secs(1);
        let folders = stream::iter(index.folders).map(|folder| async move {
            let url = join(server, &folder);
            let read = timeout_at(deadline, self.client.services(&url)).await;
            (folder, read)
        });
        let mut folders = folders.buffered(8);
        while let Some((folder, read)) = folders.next().await {
            match read {
                Ok(Ok(index)) => services.extend(index.services),
                _ => unread_folders.push(folder),
            }
        }
        services.retain(|service| service.to_lowercase().contains(contains));
        let truncated = services.len() > MOST_NAMES;
        services.truncate(MOST_NAMES);
        Ok(LayersResult::Services {
            server_url: server.to_string(),
            parcel_service,
            services,
            truncated,
            unread_folders,
        })
    }

    async fn layers_of(&self, service: &Url, contains: &str) -> Result<LayersResult, ArcgisError> {
        let mut layers = self.client.layers(service).await?;
        let has = |text: &str| text.to_lowercase().contains(contains);
        layers.retain(|layer| {
            has(&layer.name)
                || (layer.fields.iter())
                    .any(|field| has(&field.name) || field.alias.as_deref().is_some_and(has))
        });
        let truncated = layers.len() > MOST_NAMES;
        let fields_left_out = layers.len() > MOST_WITH_FIELDS;
        let layers = layers.into_iter().take(MOST_NAMES).map(|layer| Layer {
            id: layer.id,
            name: layer.name,
            kind: layer.kind,
            fields: match fields_left_out {
                true => Vec::new(),
                false => layer.fields.into_iter().map(|field| field.name).collect(),
            },
        });
        Ok(LayersResult::Layers {
            service_url: service.to_string(),
            layers: layers.collect(),
            truncated,
            fields_left_out,
        })
    }
}

fn one(problem: Problem) -> InvalidRequest {
    vec![problem].into()
}

/// ".../rest/services/Folder/Name/MapServer/3" is the service "Folder/Name/MapServer".
fn split(parcel: &ParcelLayer) -> Option<(Url, String)> {
    const ROOT: &str = "/rest/services/";
    let layer = parcel.layer.trim_end_matches('/');
    let start = layer.to_ascii_lowercase().find(ROOT)? + ROOT.len();
    let (service, _) = layer[start..].rsplit_once('/')?;
    let server = Url::parse(&layer[..start - 1]).ok()?;
    Some((server, service.to_owned()))
}

/// Only ever a service below `server`, whatever the caller sends.
fn service_url(server: &Url, service: &str) -> Result<Url, InvalidRequest> {
    let parts: Vec<_> = service.split('/').collect();
    let is_name = |part: &&str| !matches!(*part, "" | "." | "..") && !part.contains('\\');
    let is_service = matches!(parts[..], [.., _, "FeatureServer" | "MapServer"]);
    if !is_service || !parts.iter().all(is_name) {
        let problem = Problem {
            expected: Some("a name from list_layers, such as \"Parcels/MapServer\"".into()),
            received: Some(service.into()),
            ..Problem::new(ProblemCode::InvalidValue, "service", "is not a service")
        };
        return Err(one(problem));
    }
    Ok(parts
        .iter()
        .fold(server.clone(), |url, part| join(&url, part)))
}

/// Encodes the name, so that it stays one part of the path.
fn join(url: &Url, name: &str) -> Url {
    let mut url = url.clone();
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty().push(name);
    }
    url
}

fn condition(fields: &[LayerField], request: &RowsRequest) -> Result<String, Problem> {
    if field(fields, &request.field).is_none() {
        let names: Vec<_> = fields.iter().map(|field| field.name.as_str()).collect();
        return Err(Problem {
            received: Some(request.field.as_str().into()),
            hint: Some(format!("The fields are: {}", names.join(", "))),
            ..Problem::new(ProblemCode::InvalidValue, "field", "is not in this layer")
        });
    }
    let (name, is_number) = named(fields, &request.field);
    if !is_number {
        return Ok(format!("{name} = {}", sql_text(&request.value)));
    }
    let value = request.value.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        let message = "must be a whole number for this field";
        return Err(Problem::new(ProblemCode::InvalidValue, "value", message));
    }
    Ok(equals_number(name, value))
}

fn value_labels(
    rows: &[Map<String, Value>],
    fields: &[LayerField],
) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut labels: BTreeMap<_, BTreeMap<_, _>> = BTreeMap::new();
    for (name, value) in rows.iter().flatten() {
        let Some(code) = text(value) else { continue };
        if let Some(label) = field(fields, name).and_then(|field| field.codes.get(&code)) {
            let labels = labels.entry(name.clone()).or_default();
            labels.insert(code, label.clone());
        }
    }
    labels
}
