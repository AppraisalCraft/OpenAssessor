mod support;

use openassessor::{LayersRequest, LayersResult, Lookup, RowsRequest, RowsResult};
use serde_json::{Value, json};
use support::{example_sources, test_options};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{path, query_param},
};

const SERVICE: &str = "Tax Roll/Parcels/MapServer";

async fn answer(server: &MockServer, at: &str, body: Value) {
    let answer = ResponseTemplate::new(200).set_body_json(body);
    Mock::given(path(at))
        .respond_with(answer)
        .mount(server)
        .await;
}

fn text(name: &str) -> Value {
    json!({ "name": name, "type": "esriFieldTypeString", "alias": format!("The {name}") })
}

fn owners() -> Value {
    let codes = json!([{ "code": "R", "name": "Residential" }, { "code": "C", "name": "Shop" }]);
    json!({ "id": 7, "name": "Parcel Owners", "type": "Table",
        "editingInfo": { "lastEditDate": 1700000000000_i64 },
        "fields": [text("PIN"), { "name": "ACCOUNT", "type": "esriFieldTypeInteger" },
            { "name": "USE_CD", "type": "esriFieldTypeString",
              "domain": { "type": "codedValue", "codedValues": codes } }] })
}

/// The example county, on a server that also has a folder with a tax roll and a folder that is closed.
async fn county() -> (MockServer, Lookup) {
    let server = MockServer::start().await;
    let mut sources = example_sources(&format!("{}/arcgis/rest/services", server.uri()));
    // Without the statewide source, 98001 and 99003 are not covered.
    sources.parcels.retain(|parcel| parcel.area == "99001");
    let service = |name: &str, kind: &str| json!({ "name": name, "type": kind });
    let index = json!({ "folders": ["Tax Roll", "Closed"], "services": [
        service("county", "MapServer"), service("Print", "GPServer"), service("Roads", "FeatureServer")] });
    let folder = json!({ "services": [service("Tax Roll/Parcels", "MapServer")] });
    let closed = json!({ "error": { "code": 499, "message": "Token Required" } });
    answer(&server, "/arcgis/rest/services", index).await;
    answer(&server, "/arcgis/rest/services/Tax%20Roll", folder).await;
    answer(&server, "/arcgis/rest/services/Closed", closed).await;
    let group = json!({ "id": 0, "name": "All", "type": "Group Layer", "fields": null });
    let shapes =
        json!({ "id": 1, "name": "Shapes", "type": "Feature Layer", "fields": [text("SHAPE_ID")] });
    let layers = json!({ "layers": [group, shapes], "tables": [owners()] });
    let below = |rest: &str| format!("/arcgis/rest/services/Tax%20Roll/Parcels/MapServer/{rest}");
    answer(&server, &below("layers"), layers).await;
    answer(&server, &below("7"), owners()).await;
    let lookup = Lookup::new(sources, test_options()).unwrap();
    (server, lookup)
}

fn list(service: Option<&str>, contains: Option<&str>) -> LayersRequest {
    LayersRequest {
        county: "Example County, ZZ".into(),
        service: service.map(Into::into),
        contains: contains.map(Into::into),
    }
}

fn rows(service: &str, field: &str, value: &str) -> RowsRequest {
    RowsRequest {
        county: "99001".into(),
        service: service.into(),
        layer: 7,
        field: field.into(),
        value: value.into(),
    }
}

/// Answers only this condition.
async fn rows_where(server: &MockServer, condition: &str, features: Vec<Value>) {
    let features: Vec<_> = features
        .iter()
        .map(|row| json!({ "attributes": row }))
        .collect();
    let answer = ResponseTemplate::new(200).set_body_json(json!({ "features": features }));
    Mock::given(path(
        "/arcgis/rest/services/Tax%20Roll/Parcels/MapServer/7/query",
    ))
    .and(query_param("where", condition))
    .respond_with(answer)
    .mount(server)
    .await;
}

#[tokio::test]
async fn services_of_the_server_and_its_folders() {
    let (server, lookup) = county().await;
    let all = lookup.layers(&list(None, None)).await.unwrap();
    let url = format!("{}/arcgis/rest/services", server.uri());
    assert_eq!(
        json!(all),
        json!({ "status": "services", "server_url": url, "parcel_service": "county/MapServer",
            "services": ["county/MapServer", "Roads/FeatureServer", SERVICE],
            "truncated": false, "unread_folders": ["Closed"] })
    );
    let some = lookup.layers(&list(None, Some("PARCEL"))).await.unwrap();
    assert_eq!(json!(some)["services"], json!([SERVICE]));
}

#[tokio::test]
async fn layers_of_a_service() {
    let (_server, lookup) = county().await;
    let all = lookup.layers(&list(Some(SERVICE), None)).await.unwrap();
    assert_eq!(
        json!(all)["layers"],
        json!([
            { "id": 0, "name": "All", "kind": "Group Layer" },
            { "id": 1, "name": "Shapes", "kind": "Feature Layer", "fields": ["SHAPE_ID"] },
            { "id": 7, "name": "Parcel Owners", "kind": "Table", "fields": ["PIN", "ACCOUNT", "USE_CD"] },
        ])
    );
    // By a layer's name, a field's name and a field's label.
    for (contains, ids) in [
        ("owners", vec![7]),
        ("use_", vec![7]),
        ("the shape", vec![1]),
    ] {
        let some = lookup.layers(&list(Some(SERVICE), Some(contains))).await;
        let Ok(LayersResult::Layers { layers, .. }) = some else {
            panic!("{some:?}");
        };
        assert_eq!(layers.iter().map(|layer| layer.id).collect::<Vec<_>>(), ids);
    }
}

#[tokio::test]
async fn many_layers_come_without_fields() {
    let (server, lookup) = county().await;
    let layer = |id| json!({ "id": id, "name": format!("L{id}"), "type": "Table", "fields": [text("PIN")] });
    let layers: Vec<_> = (0..600).map(layer).collect();
    let big = json!({ "layers": layers });
    answer(
        &server,
        "/arcgis/rest/services/Roads/FeatureServer/layers",
        big,
    )
    .await;
    let all = lookup
        .layers(&list(Some("Roads/FeatureServer"), None))
        .await;
    let Ok(LayersResult::Layers {
        layers,
        truncated,
        fields_left_out,
        ..
    }) = all
    else {
        panic!("{all:?}");
    };
    assert_eq!(
        (layers.len(), truncated, fields_left_out),
        (500, true, true)
    );
    assert!(layers.iter().all(|layer| layer.fields.is_empty()));
}

#[tokio::test]
async fn rows_by_text_and_by_number() {
    let (server, lookup) = county().await;
    let row = json!({ "PIN": "O'1 2", "ACCOUNT": 42, "USE_CD": "R", "OWNER": null });
    rows_where(&server, "PIN = 'O''1 2'", vec![row.clone()]).await;
    rows_where(&server, "ACCOUNT = 42", vec![row.clone(); 30]).await;
    rows_where(&server, "PIN = 'none'", vec![]).await;

    let found = json!(lookup.rows(&rows(SERVICE, "pin", "O'1 2")).await.unwrap());
    assert_eq!(found["status"], "found");
    assert_eq!(found["layer_name"], "Parcel Owners");
    assert_eq!(found["rows"], json!([row]));
    assert_eq!(
        found["value_labels"],
        json!({ "USE_CD": { "R": "Residential" } })
    );
    assert_eq!(found["truncated"], false);
    assert_eq!(found["source"]["layer_edited_at"], "2023-11-14T22:13:20Z");
    let url = found["source"]["source_page"].as_str().unwrap();
    assert!(url.ends_with("/Tax%20Roll/Parcels/MapServer/7"), "{url}");

    let many = lookup
        .rows(&rows(SERVICE, "ACCOUNT", "0042"))
        .await
        .unwrap();
    assert!(matches!(many, RowsResult::Found { rows, truncated: true, .. } if rows.len() == 25));
    let none = lookup.rows(&rows(SERVICE, "PIN", "none")).await.unwrap();
    assert!(matches!(none, RowsResult::NoMatch { .. }), "{none:?}");
}

#[tokio::test]
async fn wrong_fields_and_values_are_explained() {
    let (_server, lookup) = county().await;
    let wrong = lookup.rows(&rows(SERVICE, "1=1 OR PIN", "1")).await;
    let problem = &wrong.unwrap_err().problems[0];
    assert_eq!(problem.path, "field");
    let hint = "The fields are: PIN, ACCOUNT, USE_CD";
    assert_eq!(problem.hint.as_deref(), Some(hint));
    let wrong = lookup.rows(&rows(SERVICE, "ACCOUNT", "1 OR 1=1")).await;
    assert_eq!(wrong.unwrap_err().problems[0].path, "value");
}

#[tokio::test]
async fn only_services_of_that_server_are_asked() {
    let (server, lookup) = county().await;
    for service in [
        "",
        "Parcels",
        "MapServer",
        "../Parcels/MapServer",
        "/Parcels/MapServer",
        "a\\..\\b/MapServer",
        "https://example.com/x/MapServer",
        "Parcels/GPServer",
    ] {
        let listed = lookup.layers(&list(Some(service), None)).await;
        assert_eq!(listed.unwrap_err().problems[0].path, "service", "{service}");
        let asked = lookup.rows(&rows(service, "PIN", "1")).await;
        assert_eq!(asked.unwrap_err().problems[0].path, "service", "{service}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
    // Anything else stays part of the path.
    let odd = lookup.layers(&list(Some("a?b#c%2e/MapServer"), None)).await;
    assert!(matches!(odd, Ok(LayersResult::SourceUnavailable { .. })));
    let asked = &server.received_requests().await.unwrap()[0];
    let path = "/arcgis/rest/services/a%3Fb%23c%252e/MapServer/layers";
    assert_eq!(asked.url.path(), path);
}

#[tokio::test]
async fn not_covered_or_down() {
    let (server, lookup) = county().await;
    let elsewhere = LayersRequest {
        county: "98001".into(),
        ..Default::default()
    };
    let listed = lookup.layers(&elsewhere).await.unwrap();
    assert!(matches!(listed, LayersResult::NotCovered { .. }));
    let elsewhere = RowsRequest {
        county: "98001".into(),
        ..rows(SERVICE, "PIN", "1")
    };
    let asked = lookup.rows(&elsewhere).await.unwrap();
    assert!(matches!(asked, RowsResult::NotCovered { .. }));

    server.reset().await;
    let listed = lookup.layers(&list(None, None)).await.unwrap();
    assert!(matches!(listed, LayersResult::SourceUnavailable { .. }));
    let asked = lookup.rows(&rows(SERVICE, "PIN", "1")).await.unwrap();
    assert!(matches!(asked, RowsResult::SourceUnavailable { .. }));
}
