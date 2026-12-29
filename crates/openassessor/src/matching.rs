use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How the caller's coordinates were obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GeocodePrecision {
    Rooftop,
    Parcel,
    /// Estimated along the street, so the point may lie in no parcel or in a neighbour's.
    Interpolated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchedBy {
    ParcelNumber,
    /// The parcel with the address holds the point.
    PointAndAddress,
    /// The one parcel at the point. No address was compared.
    PointOnly,
    /// The one parcel with the address. If a point was given, it lies elsewhere, such as in the street.
    AddressOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnconfirmedReason {
    /// The record is in another ZIP code.
    AddressDiffers,
    /// The record's address cannot be read.
    AddressBlank,
    UnitNotMatched,
    /// A statewide layer has the address or parcel number, but nothing in the request (coordinates in the
    /// parcel, or for an address a city or ZIP code) shows that it is not another county's.
    PlaceNotConfirmed,
}
