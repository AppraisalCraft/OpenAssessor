mod support;

use std::collections::BTreeMap;

use openassessor::arcgis::{ArcgisClient, sql_text};
use serde_json::{Value, json};
use support::{feature, test_options};
use url::Url;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

const POINT: [[f64; 2]; 1] = [[-97.5, 30.25]];

async fn layer(body: Value) -> (MockServer, Url, ArcgisClient) {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let url = Url::parse(&format!("{}/x/MapServer/0", server.uri())).unwrap();
    (server, url, ArcgisClient::new(test_options()).unwrap())
}

#[tokio::test]
async fn request_asks_for_every_column() {
    let (server, url, client) = layer(json!({ "features": [] })).await;
    client.query(&url, "1=1", &POINT, false).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].url.path(), "/x/MapServer/0/query");
    let sent: BTreeMap<_, _> = requests[0].url.query_pairs().into_owned().collect();
    let expected = [
        ("f", "json"),
        ("where", "1=1"),
        ("outFields", "*"),
        ("outSR", "4326"),
        ("returnGeometry", "true"),
        ("inSR", "4326"),
        ("spatialRel", "esriSpatialRelIntersects"),
        ("geometryType", "esriGeometryPoint"),
        ("geometry", "-97.5,30.25"),
    ];
    assert_eq!(
        sent,
        expected
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into()
    );
}

#[tokio::test]
async fn values_arrive_untouched() {
    let attributes =
        json!({ "A": "         0", "B": -2208988800000_i64, "C": 0, "D": null, "E": 95690.5 });
    let (_server, url, client) = layer(json!({ "features": [{ "attributes": attributes }] })).await;
    let response = client.query(&url, "1=1", &[], false).await.unwrap();
    assert_eq!(
        Value::Object(response.features[0].attributes.clone()),
        attributes
    );
}

#[tokio::test]
async fn truncated_and_field_names() {
    let (_server, url, client) = layer(json!({
        "exceededTransferLimit": true,
        "fields": [{ "name": "PIN" }],
        "features": [],
    }))
    .await;
    let response = client.query(&url, "1=1", &[], false).await.unwrap();
    assert!(response.truncated);
    assert_eq!(response.fields[0].name, "PIN");
}

#[tokio::test]
async fn one_unusable_shape_keeps_the_other_features() {
    let good = feature(
        "1001",
        "101 MAIN ST",
        None,
        (-97.51..=-97.49, 30.24..=30.26),
    );
    let rings = good["geometry"]["rings"].clone();
    let (_server, url, client) = layer(json!({
        "spatialReference": { "wkid": 4326, "latestWkid": 4326 },
        "features": [
            good,
            { "attributes": { "PIN": "1002" } },
            { "attributes": { "PIN": "1003" }, "geometry": {
                "curveRings": [[[0, 0], { "c": [[3, 3], [1, 4]] }, [0, 0]]] } },
        ],
    }))
    .await;
    let response = client.query(&url, "1=1", &POINT, false).await.unwrap();
    let shapes: Vec<_> = response
        .features
        .iter()
        .map(|feature| json!(feature.rings))
        .collect();
    assert_eq!(shapes, [rings, Value::Null, Value::Null]);
}

#[tokio::test]
async fn several_points_and_their_answer() {
    let (server, url, client) = layer(json!({
        "spatialReference": { "wkid": 4326 },
        "features": [
            { "attributes": {}, "geometry": { "x": -97.5, "y": 30.25 } },
            { "attributes": {}, "geometry": { "x": "NaN", "y": "NaN" } },
        ],
    }))
    .await;
    let points = [[-97.5, 30.25], [-97.6, 30.25]];
    let response = client.query(&url, "1=1", &points, true).await.unwrap();
    let found: Vec<_> = response.features.iter().map(|f| f.point).collect();
    assert_eq!(found, [Some([-97.5, 30.25]), None]);
    let requests = server.received_requests().await.unwrap();
    let sent: BTreeMap<_, _> = requests[0].url.query_pairs().into_owned().collect();
    assert_eq!(sent["geometryType"], "esriGeometryMultipoint");
    let geometry: Value = serde_json::from_str(&sent["geometry"]).unwrap();
    assert_eq!(geometry["points"], json!([[-97.5, 30.25], [-97.6, 30.25]]));
}

#[tokio::test]
async fn layer_details() {
    let (_server, url, client) = layer(json!({
        "editingInfo": { "lastEditDate": 1700000000000_i64 },
        "fields": [
            { "name": "SOLD", "type": "esriFieldTypeDateOnly", "alias": "Sold", "domain": null },
            { "name": "BIG", "type": "esriFieldTypeBigInteger", "domain": {
                "type": "codedValue",
                "codedValues": [{ "code": "R", "name": "Residential" }, { "code": 1, "name": "One" }],
            } },
        ],
    }))
    .await;
    let info = client.layer_info(&url).await.unwrap();
    assert_eq!(info.fields[0].kind, "esriFieldTypeDateOnly");
    assert_eq!(info.fields[0].alias.as_deref(), Some("Sold"));
    assert!(info.fields[0].codes.is_empty());
    assert_eq!(info.fields[1].kind, "esriFieldTypeBigInteger");
    assert_eq!(
        json!(info.fields[1].codes),
        json!({ "R": "Residential", "1": "One" })
    );
    assert_eq!(info.last_edit.unwrap().as_second(), 1_700_000_000);
}

#[test]
fn sql_text_doubles_quotes() {
    assert_eq!(sql_text("1' OR '1'='1"), "'1'' OR ''1''=''1'");
}
