//! The tools, defined once for MCP, REST and the command line.
// Adapted from CompLocker crates/complocker/src/contract.rs and dispatcher.rs (same owner).
#[cfg(feature = "rest")]
use schemars::SchemaGenerator;
use schemars::{
    JsonSchema, Schema,
    generate::{Contract, SchemaSettings},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    Coverage, InvalidRequest, LayersRequest, LayersResult, Lookup, LookupRequest, LookupResult,
    Problem, ProblemCode, RowsRequest, RowsResult,
};

/// Method of a tool's REST route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Arguments in the query string. Every one is text.
    Get,
    /// Arguments as a JSON object.
    Post,
}

pub struct ToolSpec {
    pub route: Route,
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: fn() -> Value,
    pub reply_schema: fn() -> Value,
    #[cfg(feature = "rest")]
    pub(crate) describe: fn(&mut SchemaGenerator) -> (Schema, Schema),
}

pub const TOOLS: &[ToolSpec] = &[
    tool::<LookupRequest, LookupResult>(
        "lookup_property",
        "Look up a US property's record on its county's or state's official server. Give the county, and the \
         address (house_number and street), the coordinates, or the parcel_number. Send address and \
         coordinates together when you have both. A found record holds every published field, unchanged, and \
         source_page to cite. matched_by point_only with estimated coordinates can be a neighbor's parcel: \
         check it. source_unavailable means the server is down or refused, not that there is no record. \
         If the record lacks a detail the user asked for, such as assessed value or year built, call list_layers next.",
        Route::Post,
    ),
    tool::<CoverageRequest, CoverageReply>(
        "check_coverage",
        "Tell whether a county is covered and which searches it supports. Give a county, or a state for a \
         short list of all its counties. Reads only the built-in list, so it does not tell whether a server is up.",
        Route::Get,
    ),
    tool::<LayersRequest, LayersResult>(
        "list_layers",
        "Find where a county publishes a detail that lookup_property did not return, such as owner, assessed \
         value, sales, year built, building size or zoning. Call it after lookup_property, not first. With \
         only a county, it lists the server's services. Call it again with one of them as service for that \
         service's layers and tables, with their fields. Always check parcel_service first, even if others \
         look closer: it often holds the assessor's tables too. Then try services named like \
         assessor, parcel, tax or property. contains shortens either list. Then call query_layer.",
        Route::Get,
    ),
    tool::<RowsRequest, RowsResult>(
        "query_layer",
        "Get a property's rows from a layer that list_layers showed. Call it once a layer has the field you \
         need. Search by the parcel number from lookup_property, or by address if the layer has one. It \
         finds exact values only, and counties name and write parcel numbers differently between layers, so \
         after no_match try another spelling or parcel field. Choose a layer that covers the whole county, \
         and check in the row that it is the same property. Old copies are common: tell the user the \
         layer's name, and layer_edited_at when it is there.",
        Route::Post,
    ),
    tool::<NoArguments, SchemaDescription>(
        "describe_schema",
        "Show the version, the tools and the OpenAddresses commit that the source list comes from.",
        Route::Get,
    ),
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoverageRequest {
    /// A name with its state, such as "Henry County, GA", or the five-digit Census code.
    pub county: Option<String>,
    /// A name or postal code, such as "GA". Used when no county is given.
    pub state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CoverageReply {
    pub counties: Vec<Coverage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoArguments {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaDescription {
    pub version: String,
    pub tools: Vec<String>,
    pub openaddresses_commit: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolReply {
    /// True only when the call itself was wrong. A server that is down is an answer.
    pub is_error: bool,
    /// The result, or an object with `problems`.
    pub body: Value,
}

impl ToolReply {
    fn success(reply: impl Serialize) -> Self {
        match serde_json::to_value(reply) {
            Ok(body) => ToolReply {
                is_error: false,
                body,
            },
            Err(_) => Problem::new(ProblemCode::Internal, "", "unable to encode the reply").into(),
        }
    }
}

impl From<Vec<Problem>> for ToolReply {
    fn from(problems: Vec<Problem>) -> Self {
        ToolReply {
            is_error: true,
            body: json!({ "problems": problems }),
        }
    }
}

impl From<Problem> for ToolReply {
    fn from(problem: Problem) -> Self {
        vec![problem].into()
    }
}

/// Run a tool by name.
pub async fn call(lookup: &Lookup, tool: &str, arguments: &Value) -> ToolReply {
    let reply = match tool {
        "lookup_property" => match decode::<LookupRequest>(arguments) {
            Ok(request) => answer(lookup.lookup(&request).await),
            Err(problems) => Err(problems),
        },
        "list_layers" => match decode::<LayersRequest>(arguments) {
            Ok(request) => answer(lookup.layers(&request).await),
            Err(problems) => Err(problems),
        },
        "query_layer" => match decode::<RowsRequest>(arguments) {
            Ok(request) => answer(lookup.rows(&request).await),
            Err(problems) => Err(problems),
        },
        "check_coverage" => check_coverage(lookup, arguments),
        "describe_schema" => decode(arguments).map(|NoArguments {}| {
            ToolReply::success(SchemaDescription {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                tools: TOOLS.iter().map(|tool| tool.name.to_owned()).collect(),
                openaddresses_commit: lookup.sources_commit().to_owned(),
            })
        }),
        _ => Err(vec![tool_not_found()]),
    };
    reply.unwrap_or_else(ToolReply::from)
}

pub(crate) fn tool_not_found() -> Problem {
    Problem::new(ProblemCode::NotFound, "tool", "tool not found")
}

fn answer(result: Result<impl Serialize, InvalidRequest>) -> Result<ToolReply, Vec<Problem>> {
    result
        .map(ToolReply::success)
        .map_err(|error| error.problems)
}

fn check_coverage(lookup: &Lookup, arguments: &Value) -> Result<ToolReply, Vec<Problem>> {
    let request: CoverageRequest = decode(arguments)?;
    let counties = match (&request.county, &request.state) {
        (Some(county), _) => lookup.coverage(county).map(|coverage| vec![coverage]),
        (None, Some(state)) => lookup.state_coverage(state),
        (None, None) => Err(Problem::new(
            ProblemCode::MissingRequired,
            "county",
            "send a county or a state",
        )),
    };
    Ok(ToolReply::success(CoverageReply {
        counties: counties.map_err(|problem| vec![problem])?,
    }))
}

fn decode<T: DeserializeOwned>(arguments: &Value) -> Result<T, Vec<Problem>> {
    let invalid = |message: String| vec![Problem::new(ProblemCode::InvalidValue, "", message)];
    if !arguments.is_object() {
        return Err(invalid("expected an object".to_owned()));
    }
    T::deserialize(arguments).map_err(|error| invalid(error.to_string()))
}

const fn tool<Arguments: JsonSchema, Reply: JsonSchema>(
    name: &'static str,
    description: &'static str,
    route: Route,
) -> ToolSpec {
    ToolSpec {
        route,
        name,
        description,
        input_schema: || schema::<Arguments>(Contract::Deserialize).to_value(),
        reply_schema: || schema::<Reply>(Contract::Serialize).to_value(),
        #[cfg(feature = "rest")]
        describe: |generator| {
            (
                schema::<Arguments>(Contract::Deserialize),
                generator.subschema_for::<Reply>(),
            )
        },
    }
}

fn schema<T: JsonSchema>(contract: Contract) -> Schema {
    let settings = SchemaSettings::draft2020_12().with(|settings| {
        settings.contract = contract;
        settings.inline_subschemas = true;
    });
    let mut schema = settings.into_generator().into_root_schema_for::<T>();
    // MCP requires this, and an enum's schema leaves it out.
    schema.insert("type".to_owned(), "object".into());
    schema
}
