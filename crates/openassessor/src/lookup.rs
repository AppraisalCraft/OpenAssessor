//! One live lookup: ask the county's layers, then the state's, until one has the answer.

use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::time::{Instant, error::Elapsed, timeout_at};
use url::Url;

use crate::{
    InvalidRequest, Problem, ProblemCode,
    address::{AddressKeys, SearchWords, address_keys, normalized_words, search_words},
    arcgis::{ArcgisClient, ArcgisError, Feature, LayerField, QueryResponse, sql_text},
    boundary::Boundary,
    http::{HttpOptions, ProxySetting},
    matching::{GeocodePrecision, MatchedBy, UnconfirmedReason},
    source::{AddressLayer, County, ParcelLayer, Sources},
};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
/// Kept for each layer or search still to be asked, so a silent server does not use up all the time.
const RESERVED: Duration = Duration::from_secs(2);
/// Allows for the rounding of reprojected shapes.
const COVERING_METERS: f64 = 1.0;
/// More would make a request too long for some servers.
const MOST_POINTS: usize = 30;

/// Give a parcel number, or latitude and longitude, or house number and street, or all four of these. A
/// parcel number takes precedence.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LookupRequest {
    /// A name with its state, such as "Henry County, GA", or the five-digit Census code.
    pub county: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    /// Interpolated when left out: the address is then searched before the coordinates. Otherwise the
    /// coordinates come first. The other is used when the first finds no parcel.
    pub precision: Option<GeocodePrecision>,
    pub house_number: Option<String>,
    /// Without the unit, which belongs in `unit`.
    pub street: Option<String>,
    pub unit: Option<String>,
    /// Used only to tell records with the same address apart.
    pub city: Option<String>,
    /// Used like `city`.
    pub zip: Option<String>,
    /// With or without punctuation. Another county may use the same number, so one found in a statewide
    /// layer is `Unconfirmed` unless latitude and longitude are given too and lie in that parcel.
    pub parcel_number: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LookupResult {
    Found {
        matched_by: MatchedBy,
        /// `None` when the layer has no known parcel number column, or no value in it.
        parcel_number: Option<String>,
        /// Null when the list does not name the address columns of the parcel layer. The address can
        /// still be in `fields`.
        address: Option<String>,
        source: Source,
        fields: Vec<CountyField>,
    },
    NotCovered {
        county_fips: String,
    },
    NoMatch {
        source: Source,
    },
    Ambiguous {
        source: Source,
        candidates: Vec<CandidateParcel>,
    },
    Unconfirmed {
        source: Source,
        parcel: CandidateParcel,
        reason: UnconfirmedReason,
    },
    SourceUnavailable {
        source: Source,
        reason: UnavailableReason,
    },
    SourceChanged {
        source: Source,
        missing_columns: Vec<String>,
    },
}

/// One county column exactly as published: not converted, not interpreted. Counties mean different
/// things by similar names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CountyField {
    pub name: String,
    pub label: Option<String>,
    pub kind: String,
    pub value: Value,
    /// The county's own meaning of a coded value, when the answer gives one.
    pub value_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Source {
    pub source_id: String,
    pub publisher: Option<String>,
    /// The publisher's page, or else the layer's own.
    pub source_page: String,
    pub layer_url: String,
    #[schemars(with = "Option<String>")]
    pub layer_edited_at: Option<jiff::Timestamp>,
    #[schemars(with = "String")]
    pub retrieved_at: jiff::Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CandidateParcel {
    pub parcel_number: Option<String>,
    pub address: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchBy {
    Address,
    Coordinates,
    ParcelNumber,
}

/// What the source list says about a county. It does not say that the county's server is up now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Coverage {
    pub county_fips: String,
    /// As in "Henry County, GA".
    pub county: Option<String>,
    pub covered: bool,
    /// Left out when the county is not covered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search_by: Vec<SearchBy>,
    /// Left out of the list of a whole state, as is `source_page`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_page: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    Timeout,
    Unreachable,
    AccessRefused,
    Redirected,
    ServerError,
    UnreadableResponse,
}

impl From<ArcgisError> for UnavailableReason {
    fn from(error: ArcgisError) -> Self {
        match error {
            ArcgisError::Timeout => UnavailableReason::Timeout,
            ArcgisError::Unreachable => UnavailableReason::Unreachable,
            ArcgisError::Refused => UnavailableReason::AccessRefused,
            ArcgisError::Redirected => UnavailableReason::Redirected,
            ArcgisError::Server | ArcgisError::InvalidQuery => UnavailableReason::ServerError,
            ArcgisError::Unreadable => UnavailableReason::UnreadableResponse,
        }
    }
}

struct Search {
    number: Option<String>,
    /// `[longitude, latitude]`, as every point here.
    point: Option<[f64; 2]>,
    address: Option<AddressSearch>,
    point_first: bool,
}

struct AddressSearch {
    wanted: AddressKeys,
    words: SearchWords,
    city: Option<String>,
    zip: Option<String>,
    /// To choose between several parcels with the address.
    point: Option<[f64; 2]>,
}

/// Where to look for the one parcel that holds every point.
struct Places {
    points: Vec<[f64; 2]>,
    /// `None` when the points are the caller's own.
    address: Option<AddressMatch>,
}

/// How well address records match, and so the parcel they lie in.
struct AddressMatch {
    /// False when there may be more points than these.
    complete: bool,
    point: Option<[f64; 2]>,
    doubt: Option<UnconfirmedReason>,
    /// Does not matter for a parcel that holds the caller's point.
    place_doubt: Option<UnconfirmedReason>,
}

enum Step<'a> {
    Point([f64; 2]),
    Address(&'a AddressSearch),
}

/// What to ask a parcel layer.
enum ParcelSearch<'a> {
    Number(&'a str, Option<[f64; 2]>),
    Places(&'a Places),
}

enum AddressAnswer {
    Done(LookupResult),
    /// The address layer is not the parcel layer: look there for the parcel.
    At(Places),
}

impl From<LookupResult> for AddressAnswer {
    fn from(result: LookupResult) -> Self {
        AddressAnswer::Done(result)
    }
}

enum Failure {
    Unavailable(ArcgisError),
    Changed(Vec<String>),
}

impl From<ArcgisError> for Failure {
    fn from(error: ArcgisError) -> Self {
        Failure::Unavailable(error)
    }
}

pub struct Lookup {
    pub(crate) sources: Sources,
    pub(crate) client: ArcgisClient,
}

impl Lookup {
    pub fn new(sources: Sources, http: HttpOptions) -> Result<Lookup, Problem> {
        Ok(Lookup {
            sources,
            client: ArcgisClient::new(http)?,
        })
    }

    pub fn with_embedded_sources(proxy: Option<ProxySetting>) -> Result<Lookup, Problem> {
        let http = HttpOptions {
            proxy,
            ..HttpOptions::default()
        };
        Lookup::new(Sources::embedded().clone(), http)
    }

    /// Reads only the source list. The county is given as in [`LookupRequest`].
    pub fn coverage(&self, county: &str) -> Result<Coverage, Problem> {
        Ok(self.coverage_of(&self.sources.find_county(county)?))
    }

    /// Every county of a state, given by its name or postal code, with or without a source.
    /// `source_id` and `source_page` are left out, because Texas alone has 254 counties.
    pub fn state_coverage(&self, state: &str) -> Result<Vec<Coverage>, Problem> {
        let Some(state) = self.sources.find_state(state) else {
            let message = "is not a known state";
            return Err(Problem::new(ProblemCode::InvalidValue, "state", message));
        };
        let counties = self.sources.counties.iter();
        let counties = counties.filter(|county| county.fips.starts_with(&state.fips));
        let coverage = |county: &County| Coverage {
            source_id: None,
            source_page: None,
            ..self.coverage_of(&county.fips)
        };
        Ok(counties.map(coverage).collect())
    }

    /// The OpenAddresses commit that the source list comes from.
    pub fn sources_commit(&self) -> &str {
        &self.sources.commit
    }

    fn coverage_of(&self, area: &str) -> Coverage {
        let parcels = self.sources.parcels_for(area);
        let first = parcels.first().map(|parcel| Source::of(parcel));
        let mut search_by = Vec::new();
        if first.is_some() {
            let has_address = !self.sources.addresses_for(area).is_empty();
            search_by.extend(has_address.then_some(SearchBy::Address));
            search_by.push(SearchBy::Coordinates);
            let has_number = parcels.iter().any(|parcel| parcel.pid.is_some());
            search_by.extend(has_number.then_some(SearchBy::ParcelNumber));
        }
        let (source_id, source_page) = first.map(|s| (s.source_id, s.source_page)).unzip();
        Coverage {
            county_fips: area.to_owned(),
            county: self.sources.county_name(area),
            covered: !parcels.is_empty(),
            search_by,
            source_id,
            source_page,
        }
    }

    /// `Err` means the request itself is wrong and nothing was sent.
    pub async fn lookup(&self, request: &LookupRequest) -> Result<LookupResult, InvalidRequest> {
        let county = self.sources.find_county(&request.county);
        let (county_fips, search) = match (county, read_request(request)) {
            (Ok(county), Ok(search)) => (county, search),
            (county, search) => {
                let problems = county
                    .err()
                    .into_iter()
                    .chain(search.err().unwrap_or_default());
                return Err(problems.collect::<Vec<_>>().into());
            }
        };
        let mut parcels = self.sources.parcels_for(&county_fips);
        let addresses = self.sources.addresses_for(&county_fips);
        if parcels.is_empty() {
            return Ok(LookupResult::NotCovered { county_fips });
        }
        let unsupported = |message| {
            let problem = Problem::new(ProblemCode::MissingRequired, "latitude", message);
            Err(vec![problem].into())
        };
        let deadline = Instant::now() + LOOKUP_TIMEOUT;
        if let Some(number) = &search.number {
            parcels.retain(|parcel| parcel.pid.is_some());
            if parcels.is_empty() {
                return unsupported(
                    "no parcel number column is known for this county: send latitude and longitude",
                );
            }
            let search = ParcelSearch::Number(number, search.point);
            return Ok(self.in_parcels(&parcels, &search, deadline).await);
        }

        let address = search.address.as_ref().filter(|_| !addresses.is_empty());
        let steps = [search.point.map(Step::Point), address.map(Step::Address)];
        let mut steps: Vec<_> = steps.into_iter().flatten().collect();
        if steps.is_empty() {
            return unsupported(
                "no address columns are known for this county: send latitude and longitude, or a parcel_number",
            );
        }
        if !search.point_first {
            steps.reverse();
        }
        let mut attempts = Attempts::new(steps.len(), deadline);
        for step in steps {
            let deadline = attempts.next_deadline();
            let result = match step {
                Step::Point(point) => {
                    let places = Places {
                        points: vec![point],
                        address: None,
                    };
                    let search = ParcelSearch::Places(&places);
                    self.in_parcels(&parcels, &search, deadline).await
                }
                Step::Address(search) => {
                    self.in_addresses(&addresses, &parcels, search, deadline)
                        .await
                }
            };
            if attempts.end_with(result) {
                break;
            }
        }
        Ok(attempts.result())
    }

    async fn in_addresses(
        &self,
        addresses: &[&AddressLayer],
        parcels: &[&ParcelLayer],
        search: &AddressSearch,
        deadline: Instant,
    ) -> LookupResult {
        let mut attempts = Attempts::new(addresses.len(), deadline);
        for address in addresses {
            let own = parcels.iter().find(|p| p.layer == address.layer).copied();
            let mut source = own.map_or_else(
                || Source::new(&address.id, &address.layer, None, None),
                Source::of,
            );
            let deadline = attempts.next_deadline();
            let asked = self.by_address(address, own, search, &mut source);
            let answer = timeout_at(deadline, asked).await;
            let result = match settled(answer, source) {
                AddressAnswer::Done(result) => result,
                AddressAnswer::At(places) => {
                    let search = ParcelSearch::Places(&places);
                    self.in_parcels(parcels, &search, deadline).await
                }
            };
            if attempts.end_with(result) {
                break;
            }
        }
        attempts.result()
    }

    async fn in_parcels(
        &self,
        parcels: &[&ParcelLayer],
        search: &ParcelSearch<'_>,
        deadline: Instant,
    ) -> LookupResult {
        let mut attempts = Attempts::new(parcels.len(), deadline);
        for parcel in parcels {
            let mut source = Source::of(parcel);
            let asked = async {
                match search {
                    ParcelSearch::Number(number, point) => {
                        self.by_number(parcel, number, *point, &mut source).await
                    }
                    ParcelSearch::Places(places) => {
                        self.by_places(parcel, places, &mut source).await
                    }
                }
            };
            let answer = timeout_at(attempts.next_deadline(), asked).await;
            if attempts.end_with(settled(answer, source)) {
                break;
            }
        }
        attempts.result()
    }

    async fn by_number(
        &self,
        parcel: &ParcelLayer,
        number: &str,
        point: Option<[f64; 2]>,
        source: &mut Source,
    ) -> Result<LookupResult, Failure> {
        let pid = parcel.pid.as_deref().unwrap_or_default();
        let condition = |fields: &[LayerField]| number_condition(pid, number, fields);
        let is_statewide = parcel.area.len() == 2;
        let check_place = is_statewide && point.is_some();
        let response = self
            .query(&parcel.layer, &[pid], &condition, &[], check_place, source)
            .await?;
        let is_number = named(&response.fields, pid).1;
        let form = |number: &str| {
            let bare = bare(number);
            let start = if is_number {
                bare.len() - bare.trim_start_matches('0').len()
            } else {
                0
            };
            bare[start..].to_owned()
        };
        let same = |row: &&Feature| form(&column_text(&row.attributes, pid)) == form(number);
        let rows: Vec<_> = response.features.iter().collect();
        if !rows.iter().all(same) {
            return Err(ArcgisError::Unreadable.into());
        }
        let records = Records::new(parcel, None, &response);
        if let [row] = rows[..]
            && is_statewide
            && !response.truncated
            && !point.is_some_and(|point| holds(row, point))
        {
            let reason = UnconfirmedReason::PlaceNotConfirmed;
            return Ok(records.unconfirmed(row, reason, source));
        }
        records.only(&rows, MatchedBy::ParcelNumber, source)
    }

    async fn by_places(
        &self,
        parcel: &ParcelLayer,
        places: &Places,
        source: &mut Source,
    ) -> Result<LookupResult, Failure> {
        let everything = |_: &[LayerField]| "1=1".to_owned();
        let response = self
            .query(
                &parcel.layer,
                &[],
                &everything,
                &places.points,
                true,
                source,
            )
            .await?;
        let rows: Vec<_> = response.features.iter().collect();
        let holds_one = |row: &&Feature| places.points.iter().any(|&point| holds(row, point));
        if !rows.iter().all(holds_one) {
            return Err(ArcgisError::Unreadable.into());
        }
        let records = Records::new(parcel, None, &response);
        let Some(address) = &places.address else {
            return records.only(&rows, MatchedBy::PointOnly, source);
        };
        let is_held = |&point: &[f64; 2]| rows.iter().any(|row| holds(row, point));
        let complete = address.complete && places.points.iter().all(is_held);
        records.with_address(&rows, address.point, complete, source, |_, holds_point| {
            let place_doubt = address.place_doubt.filter(|_| !holds_point);
            address.doubt.or(place_doubt)
        })
    }

    async fn by_address(
        &self,
        address: &AddressLayer,
        own: Option<&ParcelLayer>,
        search: &AddressSearch,
        source: &mut Source,
    ) -> Result<AddressAnswer, Failure> {
        let condition = |fields: &[LayerField]| address_condition(address, &search.words, fields);
        let response = self
            .query(
                &address.layer,
                &address.needed_columns(),
                &condition,
                &[],
                own.is_none() || search.point.is_some(),
                source,
            )
            .await?;
        let mut rows: Vec<&Feature> = response.features.iter().collect();
        // The query is broad: the server must have applied it, and most rows are other properties.
        if !rows.iter().all(|row| search.explains(address, row)) {
            return Err(ArcgisError::Unreadable.into());
        }
        rows.retain(|row| search.could_be(address, row));
        if response.truncated && rows.is_empty() {
            return Err(ArcgisError::Unreadable.into());
        }
        if rows.is_empty() {
            return Ok(no_match(source).into());
        }
        let rows = search.closest(address, rows);
        let Some(parcel) = own else {
            return search.places(address, &rows, !response.truncated);
        };
        let records = Records::new(parcel, Some(address), &response);
        let result =
            records.with_address(&rows, search.point, true, source, |row, holds_point| {
                let unit = address.keys(row).map(|keys| keys.unit);
                let is_wanted = unit.as_ref() == Some(&search.wanted.unit);
                if unit.is_none() {
                    Some(UnconfirmedReason::AddressBlank)
                } else if !is_wanted && !(holds_point && search.wanted.unit.is_empty()) {
                    Some(UnconfirmedReason::UnitNotMatched)
                } else if holds_point {
                    None
                } else {
                    search.place_doubt(address, &[row])
                }
            })?;
        Ok(result.into())
    }

    /// `condition` is given the layer's columns only after the server refused the version without them: a
    /// column that holds numbers has to be compared differently.
    async fn query(
        &self,
        layer: &str,
        columns: &[&str],
        condition: &(dyn Fn(&[LayerField]) -> String + Sync),
        points: &[[f64; 2]],
        with_shapes: bool,
        source: &mut Source,
    ) -> Result<QueryResponse, Failure> {
        let url = Url::parse(layer).map_err(|_| ArcgisError::Unreachable)?;
        let untyped = condition(&[]);
        let client = &self.client;
        let mut answer = client.query(&url, &untyped, points, with_shapes).await;
        if let Err(ArcgisError::InvalidQuery) = answer {
            let info = client.layer_info(&url).await?;
            source.layer_edited_at = info.last_edit;
            all_present(columns, |name| field(&info.fields, name).is_some())?;
            let typed = condition(&info.fields);
            if typed == untyped {
                return Err(ArcgisError::Server.into());
            }
            answer = client.query(&url, &typed, points, with_shapes).await;
        }
        let answer = answer?;
        let rows = &answer.features;
        all_present(columns, |name| {
            if rows.is_empty() {
                answer.fields.is_empty() || field(&answer.fields, name).is_some()
            } else {
                rows.iter()
                    .all(|row| value(&row.attributes, name).is_some())
            }
        })?;
        Ok(answer)
    }
}

/// The layers of one search, asked in turn until one answers. Each leaves time for the
/// ones after it.
struct Attempts {
    left: usize,
    deadline: Instant,
    best: Option<LookupResult>,
}

impl Attempts {
    fn new(layers: usize, deadline: Instant) -> Attempts {
        Attempts {
            left: layers,
            deadline,
            best: None,
        }
    }

    fn next_deadline(&mut self) -> Instant {
        let now = Instant::now();
        let time = self.deadline.saturating_duration_since(now);
        let layers = u32::try_from(self.left).unwrap_or(u32::MAX);
        self.left -= 1;
        now + time
            .saturating_sub(RESERVED * (layers - 1))
            .max(time / layers)
    }

    /// Whether this answers the search. If not, it is kept when it says more than the ones before: a layer
    /// that was down or changed might have had the property.
    fn end_with(&mut self, result: LookupResult) -> bool {
        let telling = |result: &LookupResult| match result {
            LookupResult::NoMatch { .. } => 0,
            LookupResult::SourceChanged { .. } => 1,
            LookupResult::SourceUnavailable { .. } => 2,
            _ => 3,
        };
        let new = telling(&result);
        if self.best.as_ref().is_none_or(|best| new > telling(best)) {
            self.best = Some(result);
        }
        new == 3
    }

    fn result(self) -> LookupResult {
        self.best.expect("every search has a layer to ask")
    }
}

fn settled<T: From<LookupResult>>(
    answer: Result<Result<T, Failure>, Elapsed>,
    source: Source,
) -> T {
    let failure = match answer {
        Ok(Ok(answer)) => return answer,
        Ok(Err(failure)) => failure,
        Err(_) => ArcgisError::Timeout.into(),
    };
    T::from(match failure {
        Failure::Unavailable(error) => LookupResult::SourceUnavailable {
            source,
            reason: error.into(),
        },
        Failure::Changed(missing_columns) => LookupResult::SourceChanged {
            source,
            missing_columns,
        },
    })
}

impl Source {
    pub(crate) fn new(
        id: &str,
        layer: &str,
        publisher: Option<&String>,
        page: Option<&String>,
    ) -> Source {
        Source {
            source_id: id.to_owned(),
            publisher: publisher.cloned(),
            source_page: page.map_or(layer, String::as_str).to_owned(),
            layer_url: layer.to_owned(),
            layer_edited_at: None,
            retrieved_at: jiff::Timestamp::now(),
        }
    }

    fn of(parcel: &ParcelLayer) -> Source {
        let (publisher, page) = (parcel.publisher.as_ref(), parcel.website.as_ref());
        Source::new(&parcel.id, &parcel.layer, publisher, page)
    }
}

/// OpenAddresses' column names ignore case.
pub(crate) fn field<'a>(fields: &'a [LayerField], name: &str) -> Option<&'a LayerField> {
    fields.iter().find(|f| f.name.eq_ignore_ascii_case(name))
}

/// The server's spelling of a column and whether it holds numbers. Before the server has described its
/// columns, a name stands for itself and is taken to hold text.
pub(crate) fn named<'a>(fields: &'a [LayerField], name: &'a str) -> (&'a str, bool) {
    field(fields, name).map_or((name, false), |field| {
        let is_number = matches!(
            &*field.kind,
            "esriFieldTypeSmallInteger"
                | "esriFieldTypeInteger"
                | "esriFieldTypeBigInteger"
                | "esriFieldTypeSingle"
                | "esriFieldTypeDouble"
                | "esriFieldTypeOID"
        );
        (&field.name, is_number)
    })
}

fn all_present(columns: &[&str], present: impl Fn(&str) -> bool) -> Result<(), Failure> {
    let missing = columns.iter().filter(|name| !present(name));
    let missing: Vec<_> = missing.map(|&name| name.to_owned()).collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(Failure::Changed(missing))
    }
}

fn number_condition(pid: &str, number: &str, fields: &[LayerField]) -> String {
    let bare = bare(number);
    let (pid, is_number) = named(fields, pid);
    if is_number {
        return equals_number(pid, &bare);
    }
    let as_typed = format!("{pid} = {}", sql_text(number));
    if bare == number {
        return as_typed;
    }
    format!("{as_typed} OR {pid} = {}", sql_text(&bare))
}

pub(crate) fn equals_number(column: &str, digits: &str) -> String {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        // A column of numbers cannot hold it.
        return "1=0".to_owned();
    }
    let number = digits.trim_start_matches('0');
    format!(
        "{column} = {}",
        if number.is_empty() { "0" } else { number }
    )
}

/// A parcel number without its punctuation.
fn bare(number: &str) -> String {
    let characters = number.chars().filter(|c| c.is_alphanumeric());
    characters.flat_map(char::to_uppercase).collect()
}

/// Matches every record whose address could share the wanted keys, and others that the keys then reject.
fn address_condition(address: &AddressLayer, words: &SearchWords, fields: &[LayerField]) -> String {
    // The number may follow spaces or zeros.
    let numbers = ["", "% ", "%0"].map(|padding| format!("{padding}{}", words.number));
    let after = if words.number_has_more { "%" } else { " %" };
    let like =
        |column: &str, pattern: String| format!("UPPER({column}) LIKE {}", sql_text(&pattern));
    let mut condition = if let Some(full) = &address.full {
        let full = named(fields, full).0;
        let mut ways = Vec::new();
        for number in &numbers {
            let names = words.names.iter();
            ways.extend(names.map(|name| like(full, format!("{number}{after}{name}%"))));
        }
        ways.join(" OR ")
    } else {
        let mut number_ways = Vec::new();
        for column in &address.number {
            let (column, is_number) = named(fields, column);
            if is_number {
                number_ways.push(equals_number(column, words.digits()));
                continue;
            }
            for number in &numbers {
                number_ways.push(like(column, number.clone()));
                number_ways.push(like(column, format!("{number}{after}")));
            }
        }
        let mut street_ways = Vec::new();
        for column in &address.street {
            let (column, is_number) = named(fields, column);
            street_ways.extend(words.names.iter().map(|name| {
                if is_number {
                    equals_number(column, name)
                } else {
                    like(column, format!("%{name}%"))
                }
            }));
        }
        format!(
            "({}) AND ({})",
            number_ways.join(" OR "),
            street_ways.join(" OR ")
        )
    };
    if let Some(filter) = &address.filter {
        condition = format!("({filter}) AND ({condition})");
    }
    condition
}

fn read_request(request: &LookupRequest) -> Result<Search, Vec<Problem>> {
    let mut problems = Vec::new();
    let coordinates = request.latitude.zip(request.longitude);
    let point = coordinates.map(|(latitude, longitude)| [longitude, latitude]);
    let precision = request.precision.unwrap_or(GeocodePrecision::Interpolated);
    let point_first = precision != GeocodePrecision::Interpolated;
    let invalid = |path, message| Problem::new(ProblemCode::InvalidValue, path, message);
    if let Some(number) = &request.parcel_number {
        if bare(number).is_empty() {
            problems.push(invalid("parcel_number", "has no letters or digits"));
        }
        return if problems.is_empty() {
            Ok(Search {
                number: Some(number.trim().to_owned()),
                point,
                address: None,
                point_first,
            })
        } else {
            Err(problems)
        };
    }

    let house_number = request.house_number.as_deref();
    let address = house_number.zip(request.street.as_deref());
    let given = [
        ("latitude", request.latitude.is_some()),
        ("longitude", request.longitude.is_some()),
        ("house_number", request.house_number.is_some()),
        ("street", request.street.is_some()),
    ];
    let nothing = given.iter().all(|(_, given)| !given);
    for pair in given.as_chunks::<2>().0 {
        if nothing || pair[0].1 != pair[1].1 {
            let missing = pair.iter().filter(|(_, given)| !given);
            problems.extend(missing.map(|(path, _)| {
                let message = "send latitude and longitude, or house_number and street, or all four, \
                               or a parcel_number";
                Problem::new(ProblemCode::MissingRequired, path, message)
            }));
        }
    }
    if let Some((latitude, longitude)) = coordinates {
        for (path, degrees, limit) in [
            ("latitude", latitude, 90.0),
            ("longitude", longitude, 180.0),
        ] {
            if !(-limit..=limit).contains(&degrees) {
                problems.push(invalid(path, "out of range"));
            }
        }
    }
    let address = address.and_then(|(house_number, street)| {
        let unit = request.unit.as_deref();
        let wanted = address_keys(Some(house_number), Some(street), unit, None);
        if wanted.is_none() {
            problems.push(invalid(
                "house_number",
                "house_number and street do not form an address",
            ));
        }
        Some(AddressSearch {
            wanted: wanted?,
            words: search_words(house_number, street),
            city: request.city.clone(),
            zip: request.zip.clone(),
            point,
        })
    });
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(Search {
        number: None,
        point,
        address,
        point_first,
    })
}

/// One layer's answer, ready to be made into a result.
struct Records<'a> {
    parcel: &'a ParcelLayer,
    /// When the parcel layer itself has address columns.
    address: Option<&'a AddressLayer>,
    fields: &'a [LayerField],
    truncated: bool,
}

impl<'a> Records<'a> {
    fn new(
        parcel: &'a ParcelLayer,
        address: Option<&'a AddressLayer>,
        response: &'a QueryResponse,
    ) -> Records<'a> {
        Records {
            parcel,
            address,
            fields: &response.fields,
            truncated: response.truncated,
        }
    }

    /// The one record, unless the server left some out.
    fn only(
        &self,
        rows: &[&Feature],
        matched_by: MatchedBy,
        source: &Source,
    ) -> Result<LookupResult, Failure> {
        match rows {
            [] if self.truncated => Err(ArcgisError::Unreadable.into()),
            [] => Ok(no_match(source)),
            [row] if !self.truncated => Ok(self.found(row, matched_by, source)),
            _ => Ok(self.ambiguous(rows, source)),
        }
    }

    /// The parcel with the wanted address: the one that holds the caller's point, or else the only one if
    /// the list is `complete`. `doubt` is asked about it, and told whether it holds the point.
    fn with_address(
        &self,
        rows: &[&Feature],
        point: Option<[f64; 2]>,
        complete: bool,
        source: &Source,
        doubt: impl FnOnce(&Feature, bool) -> Option<UnconfirmedReason>,
    ) -> Result<LookupResult, Failure> {
        let mut held = rows.to_vec();
        held.retain(|row| point.is_some_and(|point| holds(row, point)));
        let (row, matched_by) = match (&held[..], rows) {
            _ if self.truncated => return self.only(rows, MatchedBy::AddressOnly, source),
            (_, []) => return Ok(no_match(source)),
            ([row], _) => (*row, MatchedBy::PointAndAddress),
            (_, [row]) if complete => (*row, MatchedBy::AddressOnly),
            _ => return Ok(self.ambiguous(rows, source)),
        };
        let holds_point = matched_by == MatchedBy::PointAndAddress;
        Ok(match doubt(row, holds_point) {
            Some(reason) => self.unconfirmed(row, reason, source),
            None => self.found(row, matched_by, source),
        })
    }

    fn candidate(&self, row: &Feature) -> CandidateParcel {
        let pid = self.parcel.pid.as_deref();
        let number = pid.map(|pid| column_text(&row.attributes, pid));
        let address = self.address.map(|address| address.text(row));
        CandidateParcel {
            parcel_number: number.filter(|number| !number.is_empty()),
            address: address.filter(|address| !address.is_empty()),
        }
    }

    fn ambiguous(&self, rows: &[&Feature], source: &Source) -> LookupResult {
        LookupResult::Ambiguous {
            source: source.clone(),
            candidates: rows.iter().map(|row| self.candidate(row)).collect(),
        }
    }

    fn unconfirmed(
        &self,
        row: &Feature,
        reason: UnconfirmedReason,
        source: &Source,
    ) -> LookupResult {
        LookupResult::Unconfirmed {
            source: source.clone(),
            parcel: self.candidate(row),
            reason,
        }
    }

    fn found(&self, row: &Feature, matched_by: MatchedBy, source: &Source) -> LookupResult {
        let fields = row.attributes.iter().map(|(name, value)| {
            let field = field(self.fields, name);
            let code = text(value);
            CountyField {
                name: name.clone(),
                label: field.and_then(|field| field.alias.clone()),
                kind: field.map(|field| field.kind.clone()).unwrap_or_default(),
                value: value.clone(),
                value_label: field.and_then(|field| field.codes.get(&code?).cloned()),
            }
        });
        let CandidateParcel {
            parcel_number,
            address,
        } = self.candidate(row);
        LookupResult::Found {
            matched_by,
            parcel_number,
            address,
            source: source.clone(),
            fields: fields.collect(),
        }
    }
}

fn no_match(source: &Source) -> LookupResult {
    LookupResult::NoMatch {
        source: source.clone(),
    }
}

impl AddressSearch {
    /// Whether the query that was sent can have returned this record.
    fn explains(&self, layer: &AddressLayer, row: &Feature) -> bool {
        let address = layer.text(row).to_uppercase();
        address.contains(self.words.digits())
            && self.words.names.iter().any(|name| address.contains(name))
    }

    /// On the wanted street, or with an address that names the house number but cannot be read.
    fn could_be(&self, layer: &AddressLayer, row: &Feature) -> bool {
        match layer.keys(row) {
            Some(keys) => keys.street == self.wanted.street,
            None => normalized_words(&layer.text(row), false)
                .split(' ')
                .any(|word| word == self.words.number),
        }
    }

    /// The records in the wanted place, and with the wanted unit if any has it.
    fn closest<'a>(&self, layer: &AddressLayer, rows: Vec<&'a Feature>) -> Vec<&'a Feature> {
        let mut rows = self.in_the_place(layer, rows);
        let is_wanted = |row: &&Feature| layer.keys(row).as_ref() == Some(&self.wanted);
        if !self.wanted.unit.is_empty() && rows.iter().any(is_wanted) {
            rows.retain(is_wanted);
        }
        rows
    }

    /// Where the parcel is, from the closest address records.
    fn places(
        &self,
        layer: &AddressLayer,
        rows: &[&Feature],
        complete: bool,
    ) -> Result<AddressAnswer, Failure> {
        let mut units = rows
            .iter()
            .filter_map(|row| Some(layer.keys(row)?.unit))
            .peekable();
        // Without a wanted unit, every unit at the address stands for it: they may share one parcel.
        let doubt = if units.peek().is_none() {
            Some(UnconfirmedReason::AddressBlank)
        } else if !self.wanted.unit.is_empty() && !units.any(|unit| unit == self.wanted.unit) {
            Some(UnconfirmedReason::UnitNotMatched)
        } else {
            None
        };
        let points: Option<Vec<_>> = rows.iter().map(|row| place(row)).collect();
        let mut points = points.ok_or(ArcgisError::Unreadable)?;
        points.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
        points.dedup();
        let complete = complete && points.len() <= MOST_POINTS;
        points.truncate(MOST_POINTS);
        let address = AddressMatch {
            complete,
            point: self.point,
            doubt,
            place_doubt: self.place_doubt(layer, rows),
        };
        Ok(AddressAnswer::At(Places {
            points,
            address: Some(address),
        }))
    }

    /// Whether a record has the wanted ZIP code, and city. `None` when that cannot be told.
    fn same_place(&self, layer: &AddressLayer, row: &Feature) -> [Option<bool>; 2] {
        let same = |wanted: &Option<String>, columns: &[String], key: fn(&str) -> String| {
            let wanted = key(wanted.as_deref().unwrap_or_default());
            let published = key(&joined_text(&row.attributes, columns));
            (!wanted.is_empty() && !published.is_empty()).then(|| wanted == published)
        };
        [
            same(&self.zip, &layer.postcode, zip_key),
            same(&self.city, &layer.city, city_key),
        ]
    }

    /// Why records with the wanted address may still be another town's.
    fn place_doubt(&self, layer: &AddressLayer, rows: &[&Feature]) -> Option<UnconfirmedReason> {
        // `true` when any record agrees, `false` when some can be told and none does.
        let [zip, city] = [0, 1].map(|part| {
            let same = rows.iter().map(|row| self.same_place(layer, row)[part]);
            same.max().flatten()
        });
        // A city is not held against a record: a mailing city is often not the town's own.
        if zip == Some(false) {
            return Some(UnconfirmedReason::AddressDiffers);
        }
        let is_statewide = layer.area.len() == 2;
        let confirmed = zip == Some(true) || city == Some(true);
        (is_statewide && !confirmed).then_some(UnconfirmedReason::PlaceNotConfirmed)
    }

    /// Of several records, those with the wanted ZIP code, then city. Narrows nothing unless every record
    /// says where it is, since one that does not could be the wanted one.
    fn in_the_place<'a>(
        &self,
        layer: &AddressLayer,
        mut rows: Vec<&'a Feature>,
    ) -> Vec<&'a Feature> {
        for part in [0, 1] {
            let same = |row: &Feature| self.same_place(layer, row)[part];
            if rows.len() < 2 || rows.iter().all(|row| same(row).is_none()) {
                continue;
            }
            if rows.iter().any(|row| same(row).is_none())
                || !rows.iter().any(|row| same(row) == Some(true))
            {
                break;
            }
            rows.retain(|row| same(row) == Some(true));
        }
        rows
    }
}

/// Five digits, or empty. A ZIP code stored as a number has lost its leading zeros.
fn zip_key(zip: &str) -> String {
    let zip = zip.split('-').next().unwrap_or_default().trim();
    let zip = if zip.len() == 9 {
        zip.get(..5).unwrap_or_default()
    } else {
        zip
    };
    let usable = zip.len() <= 5 && zip.bytes().all(|b| b.is_ascii_digit());
    if !usable || zip.bytes().all(|b| b == b'0') {
        return String::new();
    }
    format!("{zip:0>5}")
}

fn city_key(city: &str) -> String {
    city.trim().to_uppercase()
}

fn boundary(row: &Feature) -> Option<Boundary> {
    row.rings.as_deref().and_then(Boundary::from_esri_rings)
}

/// Where an address record is, to about a centimetre.
fn place(row: &Feature) -> Option<[f64; 2]> {
    let point = row.point.or_else(|| boundary(row)?.interior_point())?;
    Some(point.map(|degrees| (degrees * 1e7).round() / 1e7))
}

fn holds(row: &Feature, [longitude, latitude]: [f64; 2]) -> bool {
    boundary(row).is_some_and(|shape| shape.distance_meters(latitude, longitude) <= COVERING_METERS)
}

impl AddressLayer {
    /// A record's address in the form used for matching.
    fn keys(&self, row: &Feature) -> Option<AddressKeys> {
        let part = |columns: &[String]| {
            Some(joined_text(&row.attributes, columns)).filter(|text| !text.is_empty())
        };
        address_keys(
            part(&self.number).as_deref(),
            part(&self.street).as_deref(),
            part(&self.unit).as_deref(),
            part(self.full.as_slice()).as_deref(),
        )
    }

    fn text(&self, row: &Feature) -> String {
        let parts = [self.full.as_slice(), &self.number, &self.street, &self.unit];
        joined_text(&row.attributes, parts.into_iter().flatten())
    }
}

fn joined_text<'a>(
    attributes: &Map<String, Value>,
    columns: impl IntoIterator<Item = &'a String>,
) -> String {
    let texts = columns
        .into_iter()
        .map(|column| column_text(attributes, column));
    let texts: Vec<_> = texts.filter(|text| !text.is_empty()).collect();
    texts.join(" ")
}

fn value<'a>(attributes: &'a Map<String, Value>, column: &str) -> Option<&'a Value> {
    attributes.get(column).or_else(|| {
        let mut others = attributes.iter();
        others.find_map(|(name, value)| name.eq_ignore_ascii_case(column).then_some(value))
    })
}

/// A column's trimmed value, empty when it has none.
fn column_text(attributes: &Map<String, Value>, column: &str) -> String {
    let value = value(attributes, column).and_then(text);
    value.unwrap_or_default().trim().to_owned()
}

/// A published value as text.
pub(crate) fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        // A whole number in a decimal column can arrive as `101.0`; it still means 101.
        Value::Number(number) => Some(match number.as_f64() {
            Some(decimal) if number.is_f64() => decimal.to_string(),
            _ => number.to_string(),
        }),
        other => Some(other.to_string()),
    }
}
