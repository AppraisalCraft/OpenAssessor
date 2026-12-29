mod support;

use std::{ops::RangeInclusive, sync::Arc, time::Duration};

use openassessor::{
    Lookup, LookupRequest, LookupResult, MatchedBy, Problem, SearchBy, UnavailableReason,
    UnconfirmedReason,
    http::{HttpOptions, ProxySetting},
    source::{AddressLayer, ParcelLayer, Sources},
};
use serde_json::{Value, json};
use support::{answer, example_fields, example_sources, feature, test_options};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{any, path, query_param},
};

type Square = (RangeInclusive<f64>, RangeInclusive<f64>);

/// Around the requested point.
const HERE: Square = (-97.001..=-97.0, 30.0..=30.001);
const FAR: Square = (-92.001..=-92.0, 30.0..=30.001);
/// Not over the point.
const NEARBY: Square = (-97.0003..=-96.999, 30.0..=30.001);

fn request(value: Value) -> LookupRequest {
    serde_json::from_value(value).unwrap()
}

fn at(precision: &str, house_number: &str) -> LookupRequest {
    request(json!({
        "county": "99001",
        "latitude": 30.0005,
        "longitude": -97.0005,
        "precision": precision,
        "house_number": house_number,
        "street": "Main St",
    }))
}

fn by_number(parcel_number: &str) -> LookupRequest {
    request(json!({ "county": "99001", "parcel_number": parcel_number }))
}

fn at_point() -> LookupRequest {
    request(json!({ "county": "99001", "latitude": 30.0005, "longitude": -97.0005 }))
}

fn by_address(house_number: &str, street: &str) -> LookupRequest {
    request(json!({ "county": "99001", "house_number": house_number, "street": street }))
}

/// A record as it comes without a shape.
fn row(pin: &str, address: &str, unit: Option<&str>) -> Value {
    let mut record = feature(pin, address, unit, HERE);
    record.as_object_mut().unwrap().remove("geometry");
    record
}

fn row_in(pin: &str, city: &str, zip: Value) -> Value {
    let mut record = row(pin, "101 MAIN ST", None);
    record["attributes"]["SITUS_CITY"] = json!(city);
    record["attributes"]["SITUS_ZIP"] = zip;
    record
}

fn truncated(features: Vec<Value>) -> ResponseTemplate {
    let mut body = answer(features);
    body["exceededTransferLimit"] = json!(true);
    json_response(body)
}

fn main_st(house_number: u32, square: Square) -> Value {
    let pin = (900 + house_number).to_string();
    feature(&pin, &format!("{house_number} MAIN ST"), None, square)
}

fn json_response(body: impl serde::Serialize) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

fn esri_error(status: u16, code: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({ "error": { "code": code } }))
}

const COUNTY: &str = "/county/MapServer/0";
const STATE: &str = "/state/MapServer/0";
const POINTS: &str = "/points/MapServer/0";

struct County {
    server: MockServer,
    sources: Sources,
    options: HttpOptions,
}

/// One layer with an answer for searches by address and another for those by coordinates.
async fn by_where(by_address: ResponseTemplate, at_point: ResponseTemplate) -> County {
    let county = County::answering(by_address).await;
    let mock = Mock::given(query_param("where", "1=1")).respond_with(at_point);
    mock.with_priority(1).mount(&county.server).await;
    county
}

impl County {
    /// Only the county's own layers, all of which give this answer.
    async fn answering(response: ResponseTemplate) -> County {
        let server = MockServer::start().await;
        Mock::given(path(format!("{COUNTY}/query")))
            .respond_with(response)
            .mount(&server)
            .await;
        let mut sources = example_sources(&server.uri());
        sources.parcels.truncate(1);
        County {
            server,
            sources,
            options: test_options(),
        }
    }

    /// Parcels in one layer and address points in another, each with its own answer.
    async fn with_points(points: ResponseTemplate, parcels: ResponseTemplate) -> County {
        let mut county = County::answering(parcels).await;
        county.answer_at(&format!("{POINTS}/query"), points).await;
        county.address().layer = county.server.uri() + POINTS;
        county
    }

    async fn and_state(mut self, response: ResponseTemplate) -> County {
        self.sources = example_sources(&self.server.uri());
        self.answer_at(&format!("{STATE}/query"), response).await;
        self
    }

    async fn answer_at(&self, at: &str, response: ResponseTemplate) {
        let mock = Mock::given(path(at)).respond_with(response);
        mock.mount(&self.server).await;
    }

    fn parcel(&mut self) -> &mut ParcelLayer {
        &mut self.sources.parcels[0]
    }

    fn address(&mut self) -> &mut AddressLayer {
        &mut self.sources.addresses[0]
    }

    async fn with(features: Vec<Value>) -> County {
        County::answering(json_response(answer(features))).await
    }

    fn lookup(&self) -> Lookup {
        Lookup::new(self.sources.clone(), self.options.clone()).unwrap()
    }

    async fn ask(&self, request: &LookupRequest) -> LookupResult {
        self.ask_counting(request, 1).await
    }

    async fn ask_counting(&self, request: &LookupRequest, expected: usize) -> LookupResult {
        let before = self.request_count().await;
        let result = self.lookup().lookup(request).await.unwrap();
        assert_eq!(self.request_count().await - before, expected, "{result:?}");
        result
    }

    async fn request_count(&self) -> usize {
        self.server.received_requests().await.unwrap().len()
    }

    async fn last_sent(&self, name: &str) -> String {
        let requests = self.server.received_requests().await.unwrap();
        let url = &requests.last().unwrap().url;
        let (_, value) = url.query_pairs().find(|(key, _)| key == name).unwrap();
        value.into_owned()
    }
}

#[track_caller]
fn assert_unavailable(result: &LookupResult, expected: UnavailableReason) {
    match result {
        LookupResult::SourceUnavailable { reason, .. } => assert_eq!(*reason, expected),
        other => panic!("{other:?}"),
    }
}

#[track_caller]
fn assert_changed(result: &LookupResult, expected: &[&str]) {
    match result {
        LookupResult::SourceChanged {
            missing_columns, ..
        } => assert_eq!(missing_columns, expected),
        other => panic!("{other:?}"),
    }
}

#[track_caller]
fn assert_found(result: &LookupResult, number: &str, by: MatchedBy) {
    match result {
        LookupResult::Found {
            matched_by,
            parcel_number,
            ..
        } => assert_eq!((parcel_number.as_deref(), *matched_by), (Some(number), by)),
        other => panic!("{other:?}"),
    }
}

#[track_caller]
fn assert_ambiguous(result: &LookupResult, count: usize) {
    match result {
        LookupResult::Ambiguous { candidates, .. } => assert_eq!(candidates.len(), count),
        other => panic!("{other:?}"),
    }
}

#[track_caller]
fn assert_no_match(result: &LookupResult) {
    assert!(matches!(result, LookupResult::NoMatch { .. }), "{result:?}");
}

#[track_caller]
fn assert_unconfirmed(result: &LookupResult, expected: UnconfirmedReason) {
    match result {
        LookupResult::Unconfirmed { reason, .. } => assert_eq!(*reason, expected),
        other => panic!("{other:?}"),
    }
}

fn paths(problems: &[Problem]) -> Vec<&str> {
    problems.iter().map(|problem| &*problem.path).collect()
}

/// Every answer gives the same reason to a search by place and to one by parcel number.
async fn assert_matrix(
    responses: Vec<ResponseTemplate>,
    requests: usize,
    reason: UnavailableReason,
) {
    for response in responses {
        let county = County::answering(response).await;
        for request in [by_number("10-01"), at_point(), by_address("101", "Main St")] {
            assert_unavailable(&county.ask_counting(&request, requests).await, reason);
        }
    }
}

#[tokio::test]
async fn matrix_1() {
    let slow = json_response(answer(vec![])).set_delay(Duration::from_secs(5));
    let mut county = County::answering(slow).await;
    county.options.request_timeout = Duration::from_millis(200);
    let result = county.ask(&by_address("101", "Main St")).await;
    assert_unavailable(&result, UnavailableReason::Timeout);
}

#[tokio::test]
async fn matrix_2() {
    let mut county = County::with(vec![]).await;
    county.options = HttpOptions::default();
    let refused_address = county.ask_counting(&by_address("101", "Main St"), 0).await;
    assert_unavailable(&refused_address, UnavailableReason::Unreachable);

    county.options = test_options();
    county.parcel().layer = "http://127.0.0.1:1/x/MapServer/0".into();
    county.address().layer = county.parcel().layer.clone();
    let no_connection = county.ask_counting(&by_address("101", "Main St"), 0).await;
    assert_unavailable(&no_connection, UnavailableReason::Unreachable);
}

#[tokio::test]
async fn matrix_3() {
    let redirect = ResponseTemplate::new(307).insert_header("location", "/challenge");
    let county = County::answering(redirect).await;
    Mock::given(path("/challenge"))
        .respond_with(json_response(answer(vec![])))
        .expect(0)
        .mount(&county.server)
        .await;
    let result = county.ask(&by_address("101", "Main St")).await;
    assert_unavailable(&result, UnavailableReason::Redirected);
}

#[tokio::test]
async fn matrix_4() {
    let page = ResponseTemplate::new(403).set_body_raw("<html>Blocked</html>", "text/html");
    let responses = vec![page, ResponseTemplate::new(401)];
    assert_matrix(responses, 1, UnavailableReason::AccessRefused).await;
}

#[tokio::test]
async fn matrix_5() {
    let responses = [401, 403, 498, 499]
        .into_iter()
        .flat_map(|code| [esri_error(200, code), esri_error(400, code)])
        .collect();
    assert_matrix(responses, 1, UnavailableReason::AccessRefused).await;
}

#[tokio::test]
async fn matrix_6() {
    for status in [200, 400] {
        let county = County::answering(esri_error(status, 400)).await;
        Mock::given(any())
            .respond_with(esri_error(status, 400))
            .mount(&county.server)
            .await;
        let result = county.ask_counting(&by_address("101", "Main St"), 2).await;
        assert_unavailable(&result, UnavailableReason::ServerError);
    }
}

#[tokio::test]
async fn matrix_7() {
    let responses = vec![
        esri_error(200, 500),
        ResponseTemplate::new(404),
        ResponseTemplate::new(500),
    ];
    assert_matrix(responses, 1, UnavailableReason::ServerError).await;
}

#[tokio::test]
async fn matrix_8() {
    let responses = vec![
        ResponseTemplate::new(200).set_body_raw("<html>Checking</html>", "text/html"),
        ResponseTemplate::new(200).set_body_string(r#"{"features":[{"attr"#),
        json_response(json!({ "features": [{}] })),
        json_response(json!({ "fields": [] })),
    ];
    assert_matrix(responses, 1, UnavailableReason::UnreadableResponse).await;

    let mut county = County::with(vec![main_st(101, HERE)]).await;
    county.options.max_response_bytes = 64;
    let result = county.ask(&by_address("101", "Main St")).await;
    assert_unavailable(&result, UnavailableReason::UnreadableResponse);
}

#[tokio::test]
async fn matrix_9() {
    for reference in [json!(null), json!({ "wkid": 102100, "latestWkid": 3857 })] {
        let mut body = answer(vec![main_st(101, HERE)]);
        body["spatialReference"] = reference;
        let county = County::answering(json_response(body)).await;
        let result = county.ask(&at_point()).await;
        assert_unavailable(&result, UnavailableReason::UnreadableResponse);
    }
}

#[tokio::test]
async fn found_with_fields_as_published() {
    let mut record = main_st(101, HERE);
    record["attributes"]["NEW_COL"] = json!("new");
    let county = County::with(vec![record]).await;
    let result = county.ask(&by_address("101", "Main St")).await;
    assert_found(&result, "1001", MatchedBy::AddressOnly);
    let LookupResult::Found {
        fields, address, ..
    } = result
    else {
        unreachable!()
    };
    assert_eq!(address.as_deref(), Some("101 MAIN ST"));
    let names: Vec<_> = fields.iter().map(|field| field.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "PIN",
            "SITUS_ADDR",
            "UNIT",
            "SITUS_CITY",
            "SITUS_ZIP",
            "TOT_ASSD",
            "USE_CD",
            "NEW_COL"
        ]
    );
    assert_eq!(fields[2].value, json!(null));
    assert_eq!(fields[4].value, json!("         0"));
    assert_eq!(
        json!(fields[5..]),
        json!([
            { "name": "TOT_ASSD", "label": "Total Assessed Value", "kind": "esriFieldTypeDouble",
              "value": 95690.5, "value_label": null },
            { "name": "USE_CD", "label": "Use Code", "kind": "esriFieldTypeString",
              "value": "R", "value_label": "Residential" },
            // The answer did not describe this one.
            { "name": "NEW_COL", "label": null, "kind": "", "value": "new", "value_label": null },
        ])
    );
    assert_eq!(county.last_sent("outFields").await, "*");
}

#[tokio::test]
async fn source_page_on_every_status() {
    let mut lacking = main_st(101, HERE);
    let attributes = lacking["attributes"].as_object_mut().unwrap();
    attributes.remove("SITUS_ADDR");
    let twin = || main_st(101, HERE);
    for (status, response) in [
        ("found", json_response(answer(vec![twin()]))),
        ("no_match", json_response(answer(vec![]))),
        ("ambiguous", json_response(answer(vec![twin(), twin()]))),
        (
            "unconfirmed",
            json_response(answer(vec![row("1", "101 MAIN ST", Some("2"))])),
        ),
        ("source_unavailable", ResponseTemplate::new(403)),
        ("source_changed", json_response(answer(vec![lacking]))),
    ] {
        let county = County::answering(response).await;
        let result = json!(county.ask(&by_address("101", "Main St")).await);
        assert_eq!(result["status"], status);
        assert_eq!(
            json!(result["source"]["source_page"].as_str()),
            json!(county.sources.parcels[0].website)
        );
        assert_eq!(
            result["source"]["layer_url"],
            county.sources.parcels[0].layer
        );
    }

    let county = County::with(vec![twin()]).await;
    let mut elsewhere = at("rooftop", "101");
    elsewhere.county = "98001".into();
    let result = json!(county.ask_counting(&elsewhere, 0).await);
    assert_eq!(
        result,
        json!({ "status": "not_covered", "county_fips": "98001" })
    );
}

#[tokio::test]
async fn by_parcel_number() {
    let county = County::with(vec![main_st(101, HERE)]).await;
    let result = county.ask(&by_number("10-01")).await;
    assert_found(&result, "1001", MatchedBy::ParcelNumber);
    assert_eq!(
        county.last_sent("where").await,
        "PIN = '10-01' OR PIN = '1001'"
    );
    assert_eq!(county.last_sent("returnGeometry").await, "false");

    let county = County::with(vec![main_st(102, HERE)]).await;
    let result = county.ask(&by_number("10-01")).await;
    assert_unavailable(&result, UnavailableReason::UnreadableResponse);
}

#[tokio::test]
async fn parcel_number_cannot_widen_the_query() {
    let county = County::with(vec![]).await;
    for (number, sent) in [
        ("1' OR '1'='1", "PIN = '1'' OR ''1''=''1' OR PIN = '1OR11'"),
        ("10%", "PIN = '10%' OR PIN = '10'"),
    ] {
        county.ask(&by_number(number)).await;
        assert_eq!(county.last_sent("where").await, sent);
    }
}

#[tokio::test]
async fn input_errors_send_nothing() {
    let county = County::with(vec![]).await;
    let mut no_street = at("rooftop", "101");
    no_street.street = Some(" ".into());
    let mut out_of_range = at("rooftop", "101");
    out_of_range.latitude = Some(91.0);
    out_of_range.longitude = Some(f64::NAN);
    let mut bad_county = by_number("10-01");
    bad_county.county = "9900".into();
    let half = |name: &str, value: Value| request(json!({ "county": "99001", name: value }));
    let mut no_longitude = at("rooftop", "101");
    no_longitude.longitude = None;
    let mut point_out_of_range = at_point();
    point_out_of_range.latitude = Some(91.0);
    for (request, expected) in [
        (by_number(" - "), &["parcel_number"][..]),
        (half("latitude", json!(30.0)), &["longitude"]),
        (half("longitude", json!(-97.0)), &["latitude"]),
        (half("house_number", json!("101")), &["street"]),
        (half("street", json!("Main St")), &["house_number"]),
        (no_longitude, &["longitude"]),
        (
            half("precision", json!("rooftop")),
            &["latitude", "longitude", "house_number", "street"],
        ),
        (point_out_of_range, &["latitude"]),
        (by_address("Main", "Main St"), &["house_number"]),
        (no_street, &["house_number"]),
        (out_of_range, &["latitude", "longitude"]),
        (bad_county, &["county"]),
    ] {
        let problems = county.lookup().lookup(&request).await.unwrap_err().problems;
        assert_eq!(paths(&problems), expected);
    }
    assert_eq!(county.request_count().await, 0);
}

#[tokio::test]
async fn shape_the_filter_cannot_explain() {
    let mut no_geometry = main_st(101, HERE);
    no_geometry.as_object_mut().unwrap().remove("geometry");
    let projected = (-10798000.0..=-10797900.0, 3503500.0..=3503600.0);
    for record in [main_st(101, FAR), main_st(101, projected), no_geometry] {
        let county = County::with(vec![record]).await;
        let result = county.ask(&at_point()).await;
        assert_unavailable(&result, UnavailableReason::UnreadableResponse);
    }
}

#[tokio::test]
async fn empty_answer_without_metadata() {
    let county = County::answering(json_response(json!({ "features": [] }))).await;
    for request in [by_address("101", "Main St"), by_number("10-01")] {
        let result = county.ask(&request).await;
        assert!(matches!(result, LookupResult::NoMatch { .. }), "{result:?}");
    }
}

#[tokio::test]
async fn far_second_part_is_fine() {
    let mut record = main_st(101, HERE);
    let far_ring = main_st(101, FAR)["geometry"]["rings"][0].take();
    record["geometry"]["rings"]
        .as_array_mut()
        .unwrap()
        .push(far_ring);
    let county = County::with(vec![record]).await;
    let result = county.ask(&at_point()).await;
    assert_found(&result, "1001", MatchedBy::PointOnly);
}

#[tokio::test]
async fn truncated_is_never_found_or_no_match() {
    let county = County::answering(truncated(vec![main_st(101, HERE)])).await;
    assert_ambiguous(&county.ask(&by_address("101", "Main St")).await, 1);
    assert_ambiguous(&county.ask(&by_number("10-01")).await, 1);
    let county = County::answering(truncated(vec![])).await;
    let result = county.ask(&by_address("101", "Main St")).await;
    assert_unavailable(&result, UnavailableReason::UnreadableResponse);
}

#[tokio::test]
async fn unconfirmed_and_ambiguous_carry_no_fields() {
    let county = County::with(vec![row("1", "101 MAIN ST", Some("2"))]).await;
    let result = county.ask(&by_address("101", "Main St")).await;
    let LookupResult::Unconfirmed { parcel, reason, .. } = &result else {
        panic!("{result:?}");
    };
    assert_eq!(*reason, UnconfirmedReason::UnitNotMatched);
    assert_eq!(parcel.address.as_deref(), Some("101 MAIN ST 2"));
    assert!(json!(result).get("fields").is_none());

    let units = ["1", "2", "3"].map(|unit| feature(unit, "101 MAIN ST", Some(unit), HERE));
    let county = County::with(units.into()).await;
    let result = county.ask(&by_address("101", "Main St")).await;
    assert_ambiguous(&result, 3);
    let result = json!(result);
    assert_eq!(result["candidates"][1]["address"], "101 MAIN ST 2");
    assert!(result.get("fields").is_none());
}

fn fields_without_number() -> Value {
    let mut fields = example_fields();
    fields.as_array_mut().unwrap().remove(0);
    fields
}

#[tokio::test]
async fn empty_answer_missing_a_column() {
    let body = json!({ "features": [], "fields": fields_without_number() });
    let county = County::answering(json_response(body)).await;
    assert_changed(&county.ask(&by_number("10-01")).await, &["PIN"]);
}

#[tokio::test]
async fn only_a_number_search_needs_the_number_column() {
    let mut record = main_st(101, HERE);
    record["attributes"].as_object_mut().unwrap().remove("PIN");
    let county = County::with(vec![record]).await;
    for request in [
        at_point(),
        at("rooftop", "101"),
        by_address("101", "Main St"),
    ] {
        let result = json!(county.ask(&request).await);
        assert_eq!(result["status"], "found");
        assert_eq!(result["parcel_number"], json!(null));
    }
    assert_changed(&county.ask(&by_number("10-01")).await, &["PIN"]);
}

#[tokio::test]
async fn a_statewide_number_needs_its_place_confirmed() {
    let county = County::with(vec![]).await;
    let state = json_response(answer(vec![main_st(101, HERE)]));
    let county = county.and_state(state).await;
    let mut request = at_point();
    request.parcel_number = Some("10-01".into());
    let result = county.ask_counting(&request, 2).await;
    assert_found(&result, "1001", MatchedBy::ParcelNumber);
    request.longitude = Some(-96.5);
    for request in [request, by_number("10-01")] {
        let result = county.ask_counting(&request, 2).await;
        assert_unconfirmed(&result, UnconfirmedReason::PlaceNotConfirmed);
        assert_eq!(json!(result)["parcel"]["parcel_number"], "1001");
    }

    // Without a shape, the coordinates confirm nothing.
    let county = County::with(vec![]).await;
    let state = json_response(answer(vec![row("1001", "", None)]));
    let county = county.and_state(state).await;
    let mut request = at_point();
    request.parcel_number = Some("1001".into());
    let result = county.ask_counting(&request, 2).await;
    assert_unconfirmed(&result, UnconfirmedReason::PlaceNotConfirmed);
}

#[tokio::test]
async fn one_lookup_serves_several_tasks() {
    let county = County::with(vec![main_st(101, HERE)]).await;
    let lookup = Arc::new(county.lookup());
    let tasks: Vec<_> = (0..5)
        .map(|_| {
            let lookup = lookup.clone();
            tokio::spawn(async move { lookup.lookup(&by_address("101", "Main St")).await.unwrap() })
        })
        .collect();
    for task in tasks {
        assert_found(&task.await.unwrap(), "1001", MatchedBy::AddressOnly);
    }
    assert_eq!(county.request_count().await, 5);
}

#[tokio::test]
async fn proxy_password_is_not_in_the_result() {
    let mut county = County::with(vec![main_st(101, HERE)]).await;
    let proxy = ProxySetting::parse("http://someone:s3cr3t-pw@127.0.0.1:1").unwrap();
    county.options.proxy = Some(proxy);
    let result = county.ask_counting(&by_address("101", "Main St"), 0).await;
    assert!(matches!(result, LookupResult::SourceUnavailable { .. }));
    assert!(!json!(result).to_string().contains("s3cr3t-pw"));
}

#[tokio::test]
async fn point_alone() {
    for precision in [json!(null), json!("interpolated"), json!("rooftop")] {
        let mut blank = main_st(101, HERE);
        blank["attributes"]["SITUS_ADDR"] = json!(null);
        let mut county = County::with(vec![blank]).await;
        // A county without address columns is searched the same way.
        county.sources.addresses.clear();
        let mut request = at_point();
        request.precision = serde_json::from_value(precision).unwrap();
        let result = county.ask(&request).await;
        assert_found(&result, "1001", MatchedBy::PointOnly);
        assert_eq!(county.last_sent("geometryType").await, "esriGeometryPoint");
        assert_eq!(county.last_sent("where").await, "1=1");
    }

    let county = County::with(vec![]).await;
    assert_no_match(&county.ask(&at_point()).await);

    // Even with the same parcel number, two records are not known to be one parcel.
    for second in [101, 103] {
        let county = County::with(vec![main_st(101, HERE), main_st(second, HERE)]).await;
        assert_ambiguous(&county.ask(&at_point()).await, 2);
    }

    let county = County::answering(truncated(vec![main_st(101, HERE)])).await;
    assert_ambiguous(&county.ask(&at_point()).await, 1);

    // One usable shape does not make up for an unusable one.
    for other in [main_st(103, FAR), row("1003", "103 OAK ST", None)] {
        let county = County::with(vec![main_st(101, HERE), other]).await;
        let result = county.ask(&at_point()).await;
        assert_unavailable(&result, UnavailableReason::UnreadableResponse);
    }
}

#[tokio::test]
async fn address_alone_in_one_column() {
    // Neighbours that the broad query also returns.
    let others = [
        row("1", "101 N MAIN ST", None),
        row("2", "101 MAIN AVE", None),
        row("3", "101 MAINLAND ST", None),
    ];
    for published in [
        "101 MAIN ST",
        "101 Main Street",
        "  101 main st",
        "00101 MAIN ST",
    ] {
        let mut rows = others.to_vec();
        rows.push(row("1001", published, None));
        let county = County::with(rows).await;
        let result = county.ask(&by_address("101", "Main St.")).await;
        assert_found(&result, "1001", MatchedBy::AddressOnly);
        assert_eq!(
            county.last_sent("where").await,
            "UPPER(SITUS_ADDR) LIKE '101 %MAIN%' OR UPPER(SITUS_ADDR) LIKE '% 101 %MAIN%' \
             OR UPPER(SITUS_ADDR) LIKE '%0101 %MAIN%'"
        );
        assert_eq!(county.last_sent("returnGeometry").await, "false");
    }

    let county = County::with(others.to_vec()).await;
    assert_no_match(&county.ask(&by_address("101", "Main St")).await);
    let county = County::with(vec![]).await;
    assert_no_match(&county.ask(&by_address("101", "Main St")).await);
}

#[tokio::test]
async fn address_words_cannot_widen_the_query() {
    let county = County::with(vec![]).await;
    for (house_number, street, sent) in [
        ("101", "O'Brien_%' OR 1=1 St", "101 %BRIEN%"),
        ("101", "%", ""),
        ("1%' OR '1'='1", "Main St", "1%MAIN%"),
        ("101-A", "Main St", "101%MAIN%"),
        (
            "101",
            "Fifth Ave",
            "101 %5%' OR UPPER(SITUS_ADDR) LIKE '101 %FIFTH%",
        ),
        ("101", "North St", "101 %NORTH%"),
        ("101", "E St", "101 %%"),
    ] {
        let request = by_address(house_number, street);
        if sent.is_empty() {
            let problems = county.lookup().lookup(&request).await.unwrap_err().problems;
            assert_eq!(paths(&problems), ["house_number"]);
            continue;
        }
        county.ask(&request).await;
        let clause = county.last_sent("where").await;
        let start = format!("UPPER(SITUS_ADDR) LIKE '{sent}' OR ");
        assert!(clause.starts_with(&start), "{clause}");
    }
}

#[tokio::test]
async fn address_alone_in_another_zip_is_not_found() {
    let county = County::with(vec![row_in("1", "ALPHA", json!("00001"))]).await;
    for (zip, status) in [("00001", "found"), ("00002", "unconfirmed")] {
        let mut request = by_address("101", "Main St");
        request.zip = Some(zip.to_owned());
        let result = serde_json::to_value(county.ask(&request).await).unwrap();
        assert_eq!(result["status"], status, "{zip}");
    }
}

#[tokio::test]
async fn address_alone_in_two_cities() {
    let rows = |zips: [Value; 2]| {
        let [first, second] = zips;
        vec![row_in("1", "ALPHA", first), row_in("2", "BETA", second)]
    };
    let ask = |city: Option<&str>, zip: Option<&str>| {
        let mut request = by_address("101", "Main St");
        request.city = city.map(str::to_owned);
        request.zip = zip.map(str::to_owned);
        request
    };
    let county = County::with(rows([json!("00001-1234"), json!(2)])).await;
    for request in [
        ask(Some("Beta"), None),
        ask(None, Some("00002")),
        ask(Some("Gamma"), Some("00002-9999")),
    ] {
        assert_found(&county.ask(&request).await, "2", MatchedBy::AddressOnly);
    }
    for request in [
        ask(None, None),
        ask(Some("Gamma"), None),
        ask(Some("Beta"), Some("00003")),
    ] {
        assert_ambiguous(&county.ask(&request).await, 2);
    }

    // The record without a ZIP could be the wanted one.
    let county = County::with(rows([json!("00001"), json!(null)])).await;
    let result = county.ask(&ask(Some("Beta"), Some("00001"))).await;
    assert_ambiguous(&result, 2);
}

#[tokio::test]
async fn address_alone_with_units() {
    let with_unit = |unit: &str| {
        let mut request = by_address("101", "Main St");
        request.unit = Some(unit.into());
        request
    };
    let units = ["1", "2", "3"].map(|unit| row(unit, "101 MAIN ST", Some(unit)));
    let county = County::with(units.into()).await;
    let result = county.ask(&with_unit("2")).await;
    assert_found(&result, "2", MatchedBy::AddressOnly);
    for unit in ["", "9"] {
        assert_ambiguous(&county.ask(&with_unit(unit)).await, 3);
    }

    // The building's own record next to those of its units.
    let master = row("0", "101 MAIN ST", None);
    let county = County::with(vec![master, row("2", "101 MAIN ST", Some("2"))]).await;
    assert_ambiguous(&county.ask(&with_unit("")).await, 2);
    assert_found(
        &county.ask(&with_unit("2")).await,
        "2",
        MatchedBy::AddressOnly,
    );

    let county = County::with(vec![row("1", "101 MAIN ST", None)]).await;
    let result = county.ask(&with_unit("2")).await;
    assert_unconfirmed(&result, UnconfirmedReason::UnitNotMatched);

    // Its address cannot be read, so it could be the wanted one.
    let unclear = row("2", "101 MAIN ST, BLDG B", None);
    let county = County::with(vec![row("1", "101 MAIN ST", None), unclear.clone()]).await;
    assert_ambiguous(&county.ask(&by_address("101", "Main St")).await, 2);
    let county = County::with(vec![unclear]).await;
    let result = county.ask(&by_address("101", "Main St")).await;
    assert_unconfirmed(&result, UnconfirmedReason::AddressBlank);
}

#[tokio::test]
async fn address_alone_with_an_incomplete_or_wrong_answer() {
    let request = by_address("101", "Main St");
    let wanted = row("1001", "101 MAIN ST", None);
    let other = row("2", "101 MAIN AVE", None);
    let county = County::answering(truncated(vec![other.clone(), wanted])).await;
    assert_ambiguous(&county.ask(&request).await, 1);
    for response in [
        truncated(vec![other]),
        truncated(vec![]),
        // The server ignored the filter.
        json_response(answer(vec![row("3", "7 OAK ST", None)])),
    ] {
        let county = County::answering(response).await;
        let result = county.ask(&request).await;
        assert_unavailable(&result, UnavailableReason::UnreadableResponse);
    }

    let mut lacking = row("1001", "101 MAIN ST", None);
    let attributes = lacking["attributes"].as_object_mut().unwrap();
    attributes.remove("SITUS_ADDR");
    let county = County::with(vec![lacking]).await;
    assert_changed(&county.ask(&request).await, &["SITUS_ADDR"]);
}

#[tokio::test]
async fn address_alone_needs_address_columns() {
    let mut county = County::with(vec![]).await;
    county.sources.addresses.clear();
    let request = by_address("101", "Main St");
    let problems = county.lookup().lookup(&request).await.unwrap_err().problems;
    assert_eq!(paths(&problems), ["latitude"]);
    assert!(problems[0].message.contains("parcel_number"));

    let mut elsewhere = request;
    elsewhere.county = "98001".into();
    let result = county.ask_counting(&elsewhere, 0).await;
    assert!(matches!(result, LookupResult::NotCovered { .. }));
}

/// The county's layer describes its columns, all of text but those named here.
async fn describe(county: &County, numbers: &[&str]) {
    let mut fields = example_fields();
    for field in fields.as_array_mut().unwrap() {
        if numbers.contains(&field["name"].as_str().unwrap()) {
            field["type"] = json!("esriFieldTypeInteger");
        }
    }
    let edited = json!({ "lastEditDate": 1700000000000_i64 });
    let body = json!({ "fields": fields, "editingInfo": edited });
    county.answer_at(COUNTY, json_response(body)).await;
}

#[tokio::test]
async fn refused_query_then_layer_check() {
    let county = County::answering(esri_error(400, 400)).await;
    describe(&county, &[]).await;
    let result = county.ask_counting(&by_number("10-01"), 2).await;
    assert_unavailable(&result, UnavailableReason::ServerError);
    let edited = &json!(result)["source"]["layer_edited_at"];
    assert_eq!(edited, "2023-11-14T22:13:20Z");

    let county = County::answering(esri_error(400, 400)).await;
    let body = json!({ "fields": fields_without_number() });
    county.answer_at(COUNTY, json_response(body)).await;
    let result = county.ask_counting(&by_number("10-01"), 2).await;
    assert_changed(&result, &["PIN"]);
}

#[tokio::test]
async fn columns_of_numbers() {
    for published in [json!(1001), json!(1001.0)] {
        let mut record = row("", "85 STREET", None);
        record["attributes"]["PIN"] = published;
        record["attributes"]["TOT_ASSD"] = json!(101.0);
        let mut body = answer(vec![record]);
        body["fields"][0]["type"] = json!("esriFieldTypeInteger");
        for (request, sent, by) in [
            (by_number("0010-01"), "PIN = 1001", MatchedBy::ParcelNumber),
            (
                by_address("101", "85th St"),
                "(TOT_ASSD = 101) AND (UPPER(SITUS_ADDR) LIKE '%85%')",
                MatchedBy::AddressOnly,
            ),
        ] {
            let mut county = County::with(vec![]).await;
            county.server.reset().await;
            let query = format!("{COUNTY}/query");
            // Refuses to compare a number with a text.
            Mock::given(path(&*query))
                .and(query_param("where", sent))
                .respond_with(json_response(&body))
                .mount(&county.server)
                .await;
            county.answer_at(&query, esri_error(400, 400)).await;
            describe(&county, &["PIN", "TOT_ASSD"]).await;
            let address = county.address();
            address.full = None;
            // The server's spelling is used once it is known.
            address.number = vec!["tot_assd".into()];
            address.street = vec!["SITUS_ADDR".into()];
            assert_found(&county.ask_counting(&request, 3).await, "1001", by);
        }
    }
}

#[tokio::test]
async fn number_and_street_in_several_columns() {
    let mut record = row("1001", "W", None);
    record["attributes"]["SITUS_CITY"] = json!("  101");
    record["attributes"]["USE_CD"] = json!("85 STREET");
    let mut county = County::with(vec![record]).await;
    let address = county.address();
    address.full = None;
    address.number = vec!["situs_city".into()];
    address.street = vec!["SITUS_ADDR".into(), "USE_CD".into()];
    address.city.clear();
    address.filter = Some("STATUS = 'A' OR STATUS = 'B'".into());
    let result = county.ask(&by_address("101", "West 85th St")).await;
    assert_found(&result, "1001", MatchedBy::AddressOnly);
    assert_eq!(
        county.last_sent("where").await,
        "(STATUS = 'A' OR STATUS = 'B') AND \
         ((UPPER(situs_city) LIKE '101' OR UPPER(situs_city) LIKE '101 %' \
         OR UPPER(situs_city) LIKE '% 101' OR UPPER(situs_city) LIKE '% 101 %' \
         OR UPPER(situs_city) LIKE '%0101' OR UPPER(situs_city) LIKE '%0101 %') \
         AND (UPPER(SITUS_ADDR) LIKE '%85%' OR UPPER(USE_CD) LIKE '%85%'))"
    );
}

#[tokio::test]
async fn parcel_number_columns() {
    // Written with punctuation, and the column spelled in another case.
    let mut county = County::with(vec![row("10-01", "", None)]).await;
    county.parcel().pid = Some("pin".into());
    let result = county.ask(&by_number("1001")).await;
    assert_found(&result, "10-01", MatchedBy::ParcelNumber);
    let county = County::with(vec![row("10-01", "", None), row("1001", "", None)]).await;
    assert_ambiguous(&county.ask(&by_number("10-01")).await, 2);

    let mut county = County::with(vec![main_st(101, HERE)]).await;
    county.parcel().pid = None;
    let result = json!(county.ask(&at_point()).await);
    assert_eq!(result["status"], "found");
    assert_eq!(result["parcel_number"], json!(null));
    let problems = county
        .lookup()
        .lookup(&by_number("1"))
        .await
        .unwrap_err()
        .problems;
    assert_eq!(paths(&problems), ["latitude"]);
    assert_eq!(county.request_count().await, 1);
}

fn point(address: &str, unit: Option<&str>, [x, y]: [f64; 2]) -> Value {
    let mut record = row("", address, unit);
    record["geometry"] = json!({ "x": x, "y": y });
    record
}

const INSIDE: [f64; 2] = [-97.0005, 30.0005];
const ALSO_INSIDE: [f64; 2] = [-97.0004, 30.0005];
const OUTSIDE: [f64; 2] = [-96.5, 30.0005];

#[tokio::test]
async fn address_points_in_another_layer() {
    let mut in_shape = main_st(101, HERE);
    in_shape["attributes"]["SITUS_ADDR"] = json!("101 MAIN ST");
    let unit = |unit, at| point("101 MAIN ST", Some(unit), at);
    let plain = |at| point("101 MAIN ST", None, at);
    let other = point("101 MAIN AVE", None, OUTSIDE);
    for (points, wanted_unit, kind, status) in [
        (
            vec![other.clone(), plain(INSIDE)],
            "",
            "esriGeometryPoint",
            "found",
        ),
        // An address layer can hold shapes.
        (vec![in_shape], "", "esriGeometryPoint", "found"),
        (
            vec![plain(INSIDE), plain(INSIDE)],
            "",
            "esriGeometryPoint",
            "found",
        ),
        (
            vec![plain(INSIDE), plain(ALSO_INSIDE)],
            "",
            "esriGeometryMultipoint",
            "found",
        ),
        (
            vec![unit("1", INSIDE), unit("2", ALSO_INSIDE)],
            "",
            "esriGeometryMultipoint",
            "found",
        ),
        (
            vec![unit("1", OUTSIDE), unit("2", INSIDE)],
            "2",
            "esriGeometryPoint",
            "found",
        ),
        (
            vec![unit("1", INSIDE)],
            "9",
            "esriGeometryPoint",
            "unconfirmed",
        ),
        // The second point may be in another parcel.
        (
            vec![plain(INSIDE), plain(OUTSIDE)],
            "",
            "esriGeometryMultipoint",
            "ambiguous",
        ),
    ] {
        let parcel = json_response(answer(vec![main_st(7, HERE)]));
        let county = County::with_points(json_response(answer(points)), parcel).await;
        let mut request = by_address("101", "Main St");
        request.unit = Some(wanted_unit.into());
        let result = county.ask_counting(&request, 2).await;
        assert_eq!(json!(result)["status"], status, "{result:?}");
        assert_eq!(county.last_sent("geometryType").await, kind);
        if status == "found" {
            assert_found(&result, "907", MatchedBy::AddressOnly);
        }
    }

    let no_parcel = || json_response(answer(vec![]));
    let county = County::with_points(json_response(answer(vec![other])), no_parcel()).await;
    assert_no_match(&county.ask(&by_address("101", "Main St")).await);
    let county = County::with_points(json_response(answer(vec![plain(INSIDE)])), no_parcel()).await;
    let result = county.ask_counting(&by_address("101", "Main St"), 2).await;
    assert_no_match(&result);

    // An incomplete list of points never leads to one parcel.
    let parcel = json_response(answer(vec![main_st(7, HERE)]));
    let county = County::with_points(truncated(vec![plain(INSIDE)]), parcel).await;
    let result = county.ask_counting(&by_address("101", "Main St"), 2).await;
    assert_ambiguous(&result, 1);

    let unplaced = json_response(answer(vec![row("", "101 MAIN ST", None)]));
    let county = County::with_points(unplaced, no_parcel()).await;
    let result = county.ask(&by_address("101", "Main St")).await;
    assert_unavailable(&result, UnavailableReason::UnreadableResponse);
    let source = &json!(result)["source"];
    assert_eq!(source["source_page"], county.server.uri() + POINTS);
}

/// The parcel layer has no address of its own to compare.
#[tokio::test]
async fn the_state_is_asked_when_the_county_has_no_answer() {
    let found = || json_response(answer(vec![main_st(101, HERE)]));
    let nothing = || json_response(answer(vec![]));
    let changed = || json_response(json!({ "features": [], "fields": fields_without_number() }));
    let down = || ResponseTemplate::new(500);
    // The state's parcel numbers are not certain to be this county's.
    for (county, state, requests, by_point, by_its_number) in [
        (found(), down(), 1, "found", "found"),
        (nothing(), found(), 2, "found", "unconfirmed"),
        (down(), found(), 2, "found", "unconfirmed"),
        (changed(), found(), 2, "found", "unconfirmed"),
        (nothing(), nothing(), 2, "no_match", "no_match"),
        (
            down(),
            nothing(),
            2,
            "source_unavailable",
            "source_unavailable",
        ),
        (
            nothing(),
            down(),
            2,
            "source_unavailable",
            "source_unavailable",
        ),
        (changed(), nothing(), 2, "no_match", "source_changed"),
    ] {
        let county = County::answering(county).await.and_state(state).await;
        for (request, status) in [(at_point(), by_point), (by_number("1001"), by_its_number)] {
            let result = json!(county.ask_counting(&request, requests).await);
            assert_eq!(result["status"], status);
            if status == "found" && requests == 2 {
                assert_eq!(result["source"]["source_id"], "us/zz/statewide");
                // The state's entry names no page, so the layer stands for it.
                assert_eq!(result["source"]["source_page"], county.server.uri() + STATE);
            }
        }
    }
}

#[tokio::test]
async fn a_silent_county_leaves_time_for_the_state() {
    let silent = json_response(answer(vec![])).set_delay(Duration::from_secs(20));
    let found = json_response(answer(vec![main_st(101, HERE)]));
    let county = County::answering(silent).await.and_state(found).await;
    let result = county.ask_counting(&at_point(), 2).await;
    assert_found(&result, "1001", MatchedBy::PointOnly);
}

#[tokio::test]
async fn a_statewide_address_needs_its_place_confirmed() {
    let mut county = County::with(vec![row_in("1", "ALPHA", json!("00001"))]).await;
    county.sources.addresses[0].area = "99".into();
    for (city, zip, reason) in [
        (Some("Alpha"), None, None),
        (Some("Beta"), Some("00001"), None),
        (None, None, Some(UnconfirmedReason::PlaceNotConfirmed)),
        (
            Some("Beta"),
            None,
            Some(UnconfirmedReason::PlaceNotConfirmed),
        ),
        (
            Some("Alpha"),
            Some("00002"),
            Some(UnconfirmedReason::AddressDiffers),
        ),
    ] {
        let mut request = by_address("101", "Main St");
        request.city = city.map(str::to_owned);
        request.zip = zip.map(str::to_owned);
        let result = county.ask(&request).await;
        match reason {
            Some(reason) => assert_unconfirmed(&result, reason),
            None => assert_found(&result, "1", MatchedBy::AddressOnly),
        }
    }
}

#[tokio::test]
async fn coverage_sends_nothing() {
    let county = County::with(vec![])
        .await
        .and_state(json_response(json!({})))
        .await;
    let lookup = county.lookup();
    let page = "https://data.example-county.gov/parcels";
    let covered = json!({ "county_fips": "99001", "county": "Example County, ZZ", "covered": true, "source_id": "us/zz/example",
        "search_by": ["address", "coordinates", "parcel_number"], "source_page": page });
    assert_eq!(json!(lookup.coverage("99001").unwrap()), covered);
    let by_state = lookup.coverage("99003").unwrap();
    assert_eq!(by_state.source_id.as_deref(), Some("us/zz/statewide"));
    let searches = [SearchBy::Coordinates, SearchBy::ParcelNumber];
    assert_eq!(by_state.search_by, searches);
    assert_eq!(
        json!(lookup.coverage("98001").unwrap()),
        json!({ "county_fips": "98001", "county": "Other County, YY", "covered": false })
    );
    assert_eq!(lookup.coverage("9900").unwrap_err().path, "county");

    assert_eq!(json!(lookup.coverage("example, zz").unwrap()), covered);

    let state = lookup.state_coverage("Zetta").unwrap();
    let codes: Vec<_> = state.iter().map(|c| (&*c.county_fips, c.covered)).collect();
    let all = [
        ("99001", true),
        ("99003", true),
        ("99005", true),
        ("99007", true),
    ];
    assert_eq!(codes, all);
    assert!(state.iter().all(|c| c.source_page.is_none()));
    assert!(!lookup.state_coverage("yy").unwrap()[0].covered);
    assert_eq!(lookup.state_coverage("QQ").unwrap_err().path, "state");
    assert_eq!(county.request_count().await, 0);
}

#[tokio::test]
async fn an_invalid_request_lists_its_problems() {
    let county = County::with(vec![]).await;
    let mut request = at_point();
    request.county = "9900".into();
    request.latitude = Some(91.0);
    let error = county.lookup().lookup(&request).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid request: county: must name a county and its state; latitude: out of range"
    );
}

#[tokio::test]
async fn the_address_is_first_unless_the_point_is_exact() {
    for (precision, number, by) in [
        (json!("interpolated"), "1001", MatchedBy::AddressOnly),
        (json!(null), "1001", MatchedBy::AddressOnly),
        (json!("rooftop"), "1003", MatchedBy::PointOnly),
        (json!("parcel"), "1003", MatchedBy::PointOnly),
    ] {
        let by_address = json_response(answer(vec![main_st(101, NEARBY)]));
        let at_point = json_response(answer(vec![main_st(103, HERE)]));
        let county = by_where(by_address, at_point).await;
        let mut request = at("rooftop", "101");
        request.precision = serde_json::from_value(precision).unwrap();
        assert_found(&county.ask(&request).await, number, by);
    }
}

#[tokio::test]
async fn the_other_search_is_used_when_the_first_finds_no_parcel() {
    let found = |house_number, square| json_response(answer(vec![main_st(house_number, square)]));
    let nothing = || json_response(answer(vec![]));
    let down = || ResponseTemplate::new(500);
    let mut lacking = main_st(101, HERE);
    let attributes = lacking["attributes"].as_object_mut().unwrap();
    attributes.remove("SITUS_ADDR");
    let changed = json_response(answer(vec![lacking]));
    for first in [nothing(), down(), changed] {
        let county = by_where(first, found(103, HERE)).await;
        let result = county.ask_counting(&at("interpolated", "101"), 2).await;
        assert_found(&result, "1003", MatchedBy::PointOnly);
    }
    for first in [nothing(), down()] {
        let county = by_where(found(101, NEARBY), first).await;
        let result = county.ask_counting(&at("rooftop", "101"), 2).await;
        assert_found(&result, "1001", MatchedBy::AddressOnly);
    }
    for precision in ["interpolated", "rooftop"] {
        let county = by_where(nothing(), nothing()).await;
        assert_no_match(&county.ask_counting(&at(precision, "101"), 2).await);
        for (by_address, at_point) in [(down(), nothing()), (nothing(), down())] {
            let county = by_where(by_address, at_point).await;
            let result = county.ask_counting(&at(precision, "101"), 2).await;
            assert_unavailable(&result, UnavailableReason::ServerError);
        }

        let mut county = by_where(down(), found(103, HERE)).await;
        county.sources.addresses.clear();
        let result = county.ask(&at(precision, "101")).await;
        assert_found(&result, "1003", MatchedBy::PointOnly);
    }
}

#[tokio::test]
async fn a_silent_address_search_leaves_time_for_the_point() {
    let silent = json_response(answer(vec![])).set_delay(Duration::from_secs(20));
    let county = by_where(silent, json_response(answer(vec![main_st(103, HERE)]))).await;
    let result = county.ask_counting(&at("interpolated", "101"), 2).await;
    assert_found(&result, "1003", MatchedBy::PointOnly);
}

#[tokio::test]
async fn the_point_chooses_between_parcels_with_the_address() {
    let request = at("interpolated", "101");
    let parcel = |pin: &str, square| feature(pin, "101 MAIN ST", None, square);
    let county = County::with(vec![parcel("1", FAR), parcel("2", HERE)]).await;
    let result = county.ask(&request).await;
    assert_found(&result, "2", MatchedBy::PointAndAddress);
    for second in [NEARBY, HERE] {
        let first = if second == HERE { HERE } else { FAR };
        let county = County::with(vec![parcel("1", first), parcel("2", second)]).await;
        assert_ambiguous(&county.ask(&request).await, 2);
    }

    // The same with the address in another layer.
    let points = || {
        let at = [INSIDE, OUTSIDE].map(|at| point("101 MAIN ST", None, at));
        json_response(answer(at.into()))
    };
    let around_outside = (OUTSIDE[0] - 0.0001..=OUTSIDE[0] + 0.0001, 30.0..=30.001);
    let parcels = json_response(answer(vec![main_st(7, HERE), main_st(9, around_outside)]));
    let county = County::with_points(points(), parcels).await;
    let result = county.ask_counting(&request, 2).await;
    assert_found(&result, "907", MatchedBy::PointAndAddress);
    let result = county.ask_counting(&by_address("101", "Main St"), 2).await;
    assert_ambiguous(&result, 2);
}

/// The place of a statewide address needs no other proof than the caller's point.
#[tokio::test]
async fn the_point_confirms_a_statewide_address() {
    for (square, confirmed) in [(HERE, true), (NEARBY, false)] {
        let mut county = County::with(vec![main_st(101, square)]).await;
        county.sources.addresses[0].area = "99".into();
        let result = county.ask(&at("interpolated", "101")).await;
        if confirmed {
            assert_found(&result, "1001", MatchedBy::PointAndAddress);
        } else {
            assert_unconfirmed(&result, UnconfirmedReason::PlaceNotConfirmed);
        }
    }
}

#[tokio::test]
async fn only_the_number_and_street_columns_are_needed() {
    let mut record = main_st(101, HERE);
    let attributes = record["attributes"].as_object_mut().unwrap();
    for name in ["UNIT", "SITUS_CITY", "SITUS_ZIP"] {
        attributes.remove(name);
    }
    let mut request = by_address("101", "Main St");
    request.zip = Some("00001".into());
    let county = County::with(vec![record.clone()]).await;
    assert_found(&county.ask(&request).await, "1001", MatchedBy::AddressOnly);
    request.unit = Some("2".into());
    let result = county.ask(&request).await;
    assert_unconfirmed(&result, UnconfirmedReason::UnitNotMatched);

    record["attributes"]
        .as_object_mut()
        .unwrap()
        .remove("SITUS_ADDR");
    let county = County::with(vec![record]).await;
    assert_changed(&county.ask(&request).await, &["SITUS_ADDR"]);
}
