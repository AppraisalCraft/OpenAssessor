//! ArcGIS layer queries over the HTTP module.

use std::collections::BTreeMap;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use url::Url;

use crate::{
    Problem,
    http::{HttpClient, HttpError, HttpOptions},
};

#[derive(Debug)]
pub struct QueryResponse {
    pub features: Vec<Feature>,
    pub truncated: bool,
    /// Empty when the server did not describe its columns.
    pub fields: Vec<LayerField>,
}

#[derive(Debug)]
pub struct Feature {
    pub attributes: Map<String, Value>,
    /// Positions are `[longitude, latitude]`. `None` when the server sent no plain rings.
    pub rings: Option<Vec<Vec<[f64; 2]>>>,
    pub point: Option<[f64; 2]>,
}

/// What a server or one of its folders lists.
#[derive(Debug)]
pub struct ServiceIndex {
    /// As in "Folder/Name/MapServer".
    pub services: Vec<String>,
    pub folders: Vec<String>,
}

#[derive(Debug)]
pub struct LayerInfo {
    pub id: u32,
    pub name: String,
    /// As in "Feature Layer" or "Table".
    pub kind: String,
    /// Empty for a group of layers.
    pub fields: Vec<LayerField>,
    pub last_edit: Option<jiff::Timestamp>,
}

#[derive(Debug)]
pub struct LayerField {
    pub name: String,
    pub alias: Option<String>,
    pub kind: String,
    pub codes: BTreeMap<String, String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ArcgisError {
    #[error("timed out")]
    Timeout,
    #[error("unreachable")]
    Unreachable,
    #[error("access refused")]
    Refused,
    #[error("redirected")]
    Redirected,
    #[error("server error")]
    Server,
    #[error("query rejected")]
    InvalidQuery,
    #[error("unreadable response")]
    Unreadable,
}

impl From<HttpError> for ArcgisError {
    fn from(error: HttpError) -> Self {
        match error {
            HttpError::Timeout => ArcgisError::Timeout,
            HttpError::Unreachable | HttpError::UrlNotAllowed => ArcgisError::Unreachable,
            HttpError::TooLarge => ArcgisError::Unreadable,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueryBody {
    features: Vec<EsriFeature>,
    exceeded_transfer_limit: Option<bool>,
    fields: Option<Vec<FieldBody>>,
    spatial_reference: Option<SpatialReference>,
}

// Not `serde_esri::features::Feature<2>`: one curved shape there makes the whole response unreadable.
#[derive(Deserialize)]
struct EsriFeature {
    attributes: Map<String, Value>,
    geometry: Option<EsriGeometry>,
}

#[derive(Deserialize)]
struct EsriGeometry {
    rings: Option<Vec<Vec<[f64; 2]>>>,
    // Not numbers in an empty point, which ArcGIS writes as `"NaN"`.
    x: Option<Value>,
    y: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpatialReference {
    wkid: Option<i64>,
    latest_wkid: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LayerBody {
    #[serde(default)]
    id: u32,
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    kind: String,
    fields: Option<Vec<FieldBody>>,
    editing_info: Option<EditingInfo>,
}

#[derive(Deserialize)]
struct LayersBody {
    layers: Vec<LayerBody>,
    #[serde(default)]
    tables: Vec<LayerBody>,
}

#[derive(Deserialize)]
struct IndexBody {
    services: Vec<ServiceBody>,
    #[serde(default)]
    folders: Vec<String>,
}

#[derive(Deserialize)]
struct ServiceBody {
    name: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditingInfo {
    last_edit_date: Option<i64>,
}

#[derive(Deserialize)]
struct FieldBody {
    name: String,
    alias: Option<String>,
    #[serde(rename = "type", default)]
    kind: String,
    domain: Option<Domain>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Domain {
    coded_values: Option<Vec<CodedValue>>,
}

#[derive(Deserialize)]
struct CodedValue {
    code: Value,
    name: String,
}

pub struct ArcgisClient {
    http: HttpClient,
}

impl ArcgisClient {
    pub fn new(options: HttpOptions) -> Result<ArcgisClient, Problem> {
        Ok(ArcgisClient {
            http: HttpClient::new(options)?,
        })
    }

    /// Asks for every column. With points, each `[longitude, latitude]`, only for records that hold one.
    /// Shapes come back when `with_shapes` is set or points are given.
    pub async fn query(
        &self,
        layer: &Url,
        where_clause: &str,
        points: &[[f64; 2]],
        with_shapes: bool,
    ) -> Result<QueryResponse, ArcgisError> {
        let with_shapes = with_shapes || !points.is_empty();
        let mut url = layer.clone();
        url.path_segments_mut()
            .map_err(|()| ArcgisError::Unreachable)?
            .pop_if_empty()
            .push("query");
        let mut query = vec![
            ("f", "json".to_owned()),
            ("where", where_clause.to_owned()),
            ("outFields", "*".to_owned()),
            ("outSR", "4326".to_owned()),
            ("returnGeometry", with_shapes.to_string()),
        ];
        if !points.is_empty() {
            let (kind, value) = match points {
                [[x, y]] => ("esriGeometryPoint", format!("{x},{y}")),
                _ => (
                    "esriGeometryMultipoint",
                    json!({ "points": points, "spatialReference": { "wkid": 4326 } }).to_string(),
                ),
            };
            query.extend([
                ("inSR", "4326".to_owned()),
                ("spatialRel", "esriSpatialRelIntersects".to_owned()),
                ("geometryType", kind.to_owned()),
                ("geometry", value),
            ]);
        }

        let body: QueryBody = self.fetch(&url, &query).await?;
        let in_degrees = body.spatial_reference.is_some_and(|reference| {
            reference.wkid == Some(4326) || reference.latest_wkid == Some(4326)
        });
        if with_shapes && !body.features.is_empty() && !in_degrees {
            return Err(ArcgisError::Unreadable);
        }
        Ok(QueryResponse {
            features: body
                .features
                .into_iter()
                .map(|feature| {
                    let geometry = feature.geometry;
                    let point = geometry.as_ref().and_then(|geometry| {
                        let (x, y) = (geometry.x.as_ref()?, geometry.y.as_ref()?);
                        Some([x.as_f64()?, y.as_f64()?])
                    });
                    Feature {
                        attributes: feature.attributes,
                        rings: geometry.and_then(|geometry| geometry.rings),
                        point,
                    }
                })
                .collect(),
            truncated: body.exceeded_transfer_limit.unwrap_or(false),
            fields: layer_fields(body.fields.unwrap_or_default()),
        })
    }

    pub async fn layer_info(&self, layer: &Url) -> Result<LayerInfo, ArcgisError> {
        let body: LayerBody = self.fetch(layer, &[("f", "json".to_owned())]).await?;
        if body.fields.is_none() {
            return Err(ArcgisError::Unreadable);
        }
        Ok(body.into())
    }

    /// The feature and map services of a server's `rest/services` address or of a folder below it.
    pub async fn services(&self, url: &Url) -> Result<ServiceIndex, ArcgisError> {
        let body: IndexBody = self.fetch(url, &[("f", "json".to_owned())]).await?;
        let services = body.services.into_iter();
        let services =
            services.filter(|s| matches!(s.kind.as_str(), "FeatureServer" | "MapServer"));
        Ok(ServiceIndex {
            services: services.map(|s| format!("{}/{}", s.name, s.kind)).collect(),
            folders: body.folders,
        })
    }

    /// Every layer and table of a service.
    pub async fn layers(&self, service: &Url) -> Result<Vec<LayerInfo>, ArcgisError> {
        let mut url = service.clone();
        url.path_segments_mut()
            .map_err(|()| ArcgisError::Unreachable)?
            .pop_if_empty()
            .push("layers");
        let body: LayersBody = self.fetch(&url, &[("f", "json".to_owned())]).await?;
        let layers = body.layers.into_iter().chain(body.tables);
        Ok(layers.map(LayerInfo::from).collect())
    }

    /// One request, with ArcGIS' own error answers recognized.
    async fn fetch<T: DeserializeOwned>(
        &self,
        url: &Url,
        query: &[(&str, String)],
    ) -> Result<T, ArcgisError> {
        let response = self.http.get(url, query).await?;
        match response.status {
            200 | 400 => {}
            300..=399 => return Err(ArcgisError::Redirected),
            401 | 403 => return Err(ArcgisError::Refused),
            _ => return Err(ArcgisError::Server),
        }
        let body = serde_json::from_slice::<Value>(&response.body);
        if let Some(error) = body.as_ref().ok().and_then(|body| body.get("error")) {
            return Err(match error["code"].as_i64() {
                Some(401 | 403 | 498 | 499) => ArcgisError::Refused,
                Some(400) => ArcgisError::InvalidQuery,
                _ => ArcgisError::Server,
            });
        }
        if response.status == 400 {
            return Err(ArcgisError::Server);
        }
        body.and_then(serde_json::from_value)
            .map_err(|_| ArcgisError::Unreadable)
    }
}

impl From<LayerBody> for LayerInfo {
    fn from(body: LayerBody) -> Self {
        LayerInfo {
            id: body.id,
            name: body.name,
            kind: body.kind,
            fields: layer_fields(body.fields.unwrap_or_default()),
            last_edit: body
                .editing_info
                .and_then(|info| info.last_edit_date)
                .and_then(|millis| jiff::Timestamp::from_millisecond(millis).ok()),
        }
    }
}

fn layer_fields(fields: Vec<FieldBody>) -> Vec<LayerField> {
    fields.into_iter().map(LayerField::from).collect()
}

impl From<FieldBody> for LayerField {
    fn from(field: FieldBody) -> Self {
        let codes = field.domain.and_then(|domain| domain.coded_values);
        LayerField {
            name: field.name,
            alias: field.alias,
            kind: field.kind,
            codes: codes
                .unwrap_or_default()
                .into_iter()
                .map(|coded| match coded.code {
                    Value::String(code) => (code, coded.name),
                    code => (code.to_string(), coded.name),
                })
                .collect(),
        }
    }
}

/// Quotes a value for a `where` clause.
pub fn sql_text(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}
