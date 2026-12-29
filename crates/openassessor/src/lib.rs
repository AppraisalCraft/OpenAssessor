//! Looks up official property records. Nothing is cached, saved or logged.
//!
//! ```no_run
//! use openassessor::{Lookup, LookupRequest, LookupResult};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let assessor = Lookup::with_embedded_sources(None)?;
//! let request = LookupRequest {
//!     county: "Henry County, GA".into(),
//!     latitude: Some(30.0005),
//!     longitude: Some(-97.0005),
//!     ..Default::default()
//! };
//! if let LookupResult::Found { source, fields, .. } = assessor.lookup(&request).await? {
//!     println!("{}", source.source_page);
//!     for field in fields {
//!         println!("{}: {}", field.name, field.value);
//!     }
//! }
//! # Ok(())
//! # }
//! ```

pub mod address;
pub mod arcgis;
pub mod boundary;
pub mod http;
pub mod layers;
pub mod lookup;
pub mod matching;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod problem;
#[cfg(feature = "rest")]
pub mod rest;
#[cfg(any(feature = "mcp", feature = "rest"))]
pub mod server;
pub mod source;
pub mod tools;

pub use layers::{Layer, LayersRequest, LayersResult, RowsRequest, RowsResult};
pub use lookup::{
    CandidateParcel, CountyField, Coverage, Lookup, LookupRequest, LookupResult, SearchBy, Source,
    UnavailableReason,
};
pub use matching::{GeocodePrecision, MatchedBy, UnconfirmedReason};
pub use problem::{InvalidRequest, Problem, ProblemCode};
