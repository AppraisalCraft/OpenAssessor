// Adapted from CompLocker crates/complocker-core/src/address.rs (same owner).

/// What two records must share to be the same address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressKeys {
    /// House number and street.
    pub street: String,
    /// Empty when the address has no unit.
    pub unit: String,
}

/// `None` when the address is unusable or gives two different units.
pub fn address_keys(
    house_number: Option<&str>,
    street: Option<&str>,
    unit: Option<&str>,
    full: Option<&str>,
) -> Option<AddressKeys> {
    let (street, parsed_unit) = match (house_number, street) {
        (Some(number), Some(name)) => {
            let number = normalized_words(number, false);
            let name = normalized_words(name, false);
            if !starts_with_street_number(&number) || name.is_empty() {
                return None;
            }
            (format!("{number} {name}"), None)
        }
        _ => parse_unparsed_address(full?)?,
    };
    // Check the number after LOT but retain the designation in the match key.
    let numbered_street = street.strip_prefix("LOT ").unwrap_or(&street);
    if !starts_with_street_number(numbered_street) || !numbered_street.contains(' ') {
        return None;
    }

    let street = without_padding(&folded_street(&street)).to_owned();
    let given_unit = unit
        .and_then(|unit| unit_value(normalized_words(unit, true).split_whitespace()))
        .and_then(|unit| nonempty(normalized_words(&unit, false)));
    let parsed_unit = parsed_unit.and_then(|unit| nonempty(normalized_words(&unit, false)));
    let unit = match (given_unit, parsed_unit) {
        (Some(given), Some(parsed)) if given != parsed => return None,
        (given, parsed) => given.or(parsed).unwrap_or_default(),
    };
    Some(AddressKeys { street, unit })
}

/// What to ask a county for: broad enough for every spelling of the street that shares its keys. Holds
/// only letters and digits, so nothing in it can act as SQL or as a wildcard.
pub(crate) struct SearchWords {
    /// The first word of the house number, such as `101` of `101 1/2`.
    pub number: String,
    pub number_has_more: bool,
    /// Spellings of the street's main word; one empty text when it has none, as in `E ST`.
    pub names: Vec<String>,
}

impl SearchWords {
    /// The number for a numeric column, which cannot hold the `W` of `W123`.
    pub fn digits(&self) -> &str {
        let from = self.number.find(|c: char| c.is_ascii_digit());
        let digits = &self.number[from.unwrap_or(self.number.len())..];
        let end = digits.find(|c: char| !c.is_ascii_digit());
        &digits[..end.unwrap_or(digits.len())]
    }
}

pub(crate) fn search_words(house_number: &str, street: &str) -> SearchWords {
    let number = normalized_words(house_number, false);
    let (first, rest) = number.split_once(' ').unwrap_or((&number, ""));
    let street = folded_street(&normalized_words(street, false));
    let main = street
        .split(' ')
        .filter(|word| !is_street_type(word) && !is_short_direction(word))
        .max_by_key(|word| word.len())
        .unwrap_or_default();
    let ordinal = ORDINALS.iter().find(|(_, number)| *number == main);
    let names = [main].into_iter().chain(ordinal.map(|(name, _)| *name));
    SearchWords {
        number: without_padding(first).to_owned(),
        number_has_more: !rest.is_empty(),
        names: names.map(str::to_owned).collect(),
    }
}

/// Counties write `101` as `00101`.
fn without_padding(street: &str) -> &str {
    let bare = street.trim_start_matches('0');
    if bare.starts_with(|c: char| c.is_ascii_digit()) {
        bare
    } else {
        street
    }
}

fn starts_with_street_number(street: &str) -> bool {
    street
        .split_whitespace()
        .next()
        .is_some_and(|number| number.chars().any(char::is_numeric))
}

/// `E ST` is a different street from `EAST ST`, so a direction that is itself the street's name stays
/// as written.
fn folded_street(street: &str) -> String {
    let words: Vec<&str> = street.split_whitespace().collect();
    let folded = words.iter().enumerate().map(|(index, word)| {
        let is_name = is_direction(word)
            && words
                .get(index + 1)
                .is_some_and(|next| is_street_type(fold_street_word(next)));
        if is_name {
            word
        } else {
            fold_street_word(word)
        }
    });
    folded.collect::<Vec<_>>().join(" ")
}

fn is_short_direction(word: &str) -> bool {
    matches!(word, "N" | "S" | "E" | "W" | "NE" | "NW" | "SE" | "SW")
}

fn is_direction(word: &str) -> bool {
    matches!(word, "NORTH" | "SOUTH" | "EAST" | "WEST")
}

fn is_street_type(word: &str) -> bool {
    matches!(
        word,
        "ST" | "AVE" | "RD" | "DR" | "BLVD" | "LN" | "CT" | "PL" | "HWY" | "PKWY" | "CIR" | "TER"
    )
}

/// `None` when a part after the street looks like a unit that has no known marker.
fn parse_unparsed_address(text: &str) -> Option<(String, Option<String>)> {
    let mut segments = text.split(',');
    let street = normalized_words(segments.next().unwrap_or_default(), true);
    let mut tokens = street.split_whitespace();
    let unit_marker = tokens
        .by_ref()
        .enumerate()
        .find_map(|(index, token)| (index > 0 && is_unit_marker(token)).then_some(index));
    let (street, mut unit) = match unit_marker.zip(unit_value(tokens)) {
        Some((index, value)) => (
            street
                .split_whitespace()
                .take(index)
                .collect::<Vec<_>>()
                .join(" "),
            Some(value),
        ),
        None => (street, None),
    };
    for (index, segment) in segments.enumerate() {
        let normalized = normalized_words(segment, true);
        let mut tokens = normalized.split_whitespace();
        let first = normalized.split(' ').next().unwrap_or_default();
        if index == 0
            && (first.starts_with(|c: char| c.is_ascii_digit())
                || matches!(first, "BLDG" | "BUILDING" | "LOT" | "FLOOR" | "TRLR"))
        {
            return None;
        }
        if tokens.next().is_some_and(is_unit_marker) {
            unit = unit.or_else(|| unit_value(tokens));
        }
    }
    Some((street, unit))
}

fn unit_value<'a>(tokens: impl Iterator<Item = &'a str>) -> Option<String> {
    nonempty(
        tokens
            .skip_while(|token| is_unit_marker(token))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn is_unit_marker(word: &str) -> bool {
    matches!(word, "APT" | "UNIT" | "STE" | "SUITE" | "#")
}

pub(crate) fn normalized_words(text: &str, keep_unit_marker: bool) -> String {
    let mut words = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_alphanumeric() {
            words.extend(character.to_uppercase());
        } else if character == '#' && keep_unit_marker {
            words.push_str(" # ");
        } else {
            words.push(' ');
        }
    }
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

const ORDINALS: [(&str, &str); 10] = [
    ("FIRST", "1"),
    ("SECOND", "2"),
    ("THIRD", "3"),
    ("FOURTH", "4"),
    ("FIFTH", "5"),
    ("SIXTH", "6"),
    ("SEVENTH", "7"),
    ("EIGHTH", "8"),
    ("NINTH", "9"),
    ("TENTH", "10"),
];

fn fold_street_word(word: &str) -> &str {
    // Counties write `85TH ST` as `85 STREET`.
    let ordinal = ["ST", "ND", "RD", "TH"]
        .iter()
        .find_map(|suffix| word.strip_suffix(suffix))
        .filter(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
    if let Some(number) = ordinal {
        return number;
    }
    if let Some((_, number)) = ORDINALS.iter().find(|(name, _)| *name == word) {
        return number;
    }
    match word {
        "STREET" => "ST",
        "AVENUE" | "AV" => "AVE",
        "ROAD" => "RD",
        "DRIVE" => "DR",
        "BOULEVARD" | "BL" => "BLVD",
        "LANE" => "LN",
        "COURT" => "CT",
        "PLACE" => "PL",
        "HIGHWAY" => "HWY",
        "PARKWAY" | "PY" => "PKWY",
        "CIRCLE" => "CIR",
        "TERRACE" => "TER",
        "NORTH" => "N",
        "SOUTH" => "S",
        "EAST" => "E",
        "WEST" => "W",
        "NORTHEAST" => "NE",
        "NORTHWEST" => "NW",
        "SOUTHEAST" => "SE",
        "SOUTHWEST" => "SW",
        _ => word,
    }
}

fn nonempty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(full: &str, unit: Option<&str>) -> Option<AddressKeys> {
        address_keys(None, None, unit, Some(full))
    }

    fn keys(street: &str, unit: &str) -> Option<AddressKeys> {
        Some(AddressKeys {
            street: street.into(),
            unit: unit.into(),
        })
    }

    #[test]
    fn numbered_lot_is_distinct_from_a_civic_address() {
        let lot = parsed("Lot 17 Fennimore Road", None);
        assert_eq!(lot, keys("LOT 17 FENNIMORE RD", ""));
        assert_ne!(lot, parsed("17 Fennimore Rd", None));
        for text in ["Lot 17", "Lot Fennimore Rd"] {
            assert_eq!(parsed(text, None), None);
        }
    }

    #[test]
    fn address_variants_share_keys() {
        let expected = keys("1200 PEACHTREE ST NE", "1400");
        for text in [
            "1200 Peachtree Street NE, Suite 1400, Atlanta, GA 30309",
            "1200 PEACHTREE ST NE #1400, Atlanta GA 30309-1234",
        ] {
            assert_eq!(parsed(text, None), expected);
        }
        assert_eq!(
            parsed("1200 Peachtree St Northeast, Atlanta, GA 30309", None),
            keys("1200 PEACHTREE ST NE", "")
        );
    }

    #[test]
    fn county_spellings_share_keys() {
        for (published, wanted) in [
            ("160 WEST 85 STREET", "160 W 85th St"),
            ("350 Fifth Ave", "350 5TH AVENUE"),
            ("1600 EXAMPLE PY", "1600 Example Pkwy"),
            ("10 EXAMPLE BL", "10 Example Blvd"),
            ("10 EXAMPLE AV", "10 Example Ave"),
        ] {
            assert_eq!(parsed(published, None), parsed(wanted, None), "{published}");
        }
        assert_ne!(parsed("10 85th St", None), parsed("10 86th St", None));
        assert_ne!(parsed("10 5th St", None), parsed("10 5th Ave", None));
    }

    #[test]
    fn padded_house_number() {
        assert_eq!(parsed("00101 Main St", None), keys("101 MAIN ST", ""));
        assert_eq!(parsed("0 Main St", None), keys("0 MAIN ST", ""));
    }

    #[test]
    fn main_street_word() {
        for (street, names) in [
            ("N Peachtree Street NE", &["PEACHTREE"][..]),
            ("W 85th St", &["85"]),
            ("Fifth Avenue", &["5", "FIFTH"]),
            ("Highway 9", &["9", "NINTH"]),
            ("North St", &["NORTH"]),
            ("Avenue E", &[""]),
        ] {
            assert_eq!(search_words("101", street).names, names, "{street}");
        }
        let words = search_words("0101-A", "Main St");
        assert_eq!((&*words.number, words.number_has_more), ("101", true));
        assert_eq!(search_words("W123N4", "Main St").digits(), "123");
    }

    #[test]
    fn unmarked_unit_after_a_comma_is_not_dropped() {
        for text in [
            "101 MAIN ST, 4",
            "101 MAIN ST, BLDG B",
            "101 MAIN ST, LOT 3",
        ] {
            assert_eq!(parsed(text, None), None, "{text}");
        }
        let expected = keys("101 MAIN ST", "");
        assert_eq!(parsed("101 Main St, Example, FL 33101", None), expected);
    }

    #[test]
    fn a_direction_can_be_the_street_name() {
        assert_ne!(parsed("10 E St", None), parsed("10 East St", None));
        assert_eq!(
            parsed("10 East Main St", None),
            parsed("10 E Main St", None)
        );
        assert_eq!(
            parsed("10 N East Street", None),
            parsed("10 North East St", None)
        );
    }

    #[test]
    fn unit_markers_share_keys_and_require_a_value() {
        let expected = keys("123 MAIN ST", "4");
        for text in [
            "123 Main St Apt #4",
            "123 Main St #4",
            "123 Main St, Apt #4",
        ] {
            assert_eq!(parsed(text, None), expected);
        }
        assert_eq!(
            address_keys(Some("123"), Some("Main St"), Some("4"), None),
            expected
        );
        assert_eq!(parsed("123 Main Apt", None), keys("123 MAIN APT", ""));
    }

    #[test]
    fn insufficient_address_has_no_keys() {
        for text in ["Peachtree St, Atlanta, GA", "Midtown Tower"] {
            assert_eq!(parsed(text, None), None);
        }
    }

    #[test]
    fn structured_address_requires_a_street_number() {
        assert_eq!(address_keys(Some(" "), Some("14th St"), None, None), None);
    }

    #[test]
    fn neighbours_and_units() {
        let first = parsed("101 Main St", None).unwrap();
        let neighbour = parsed("103 Main St", None).unwrap();
        let unit = parsed("101 Main Street Apt 4", None).unwrap();
        assert_ne!(first.street, neighbour.street);
        assert_eq!(first.street, unit.street);
        assert_eq!((first.unit.as_str(), unit.unit.as_str()), ("", "4"));
    }

    #[test]
    fn unit_column_with_a_marker() {
        let full = "101 MAIN ST APT 4";
        for unit in ["APT 4", "UNIT 4", "# 4", "4"] {
            assert_eq!(parsed("101 MAIN ST", Some(unit)), keys("101 MAIN ST", "4"));
            assert_eq!(parsed(full, Some(unit)), keys("101 MAIN ST", "4"));
        }
        assert_eq!(parsed("101 MAIN ST", Some("APT")), keys("101 MAIN ST", ""));
        assert_eq!(parsed(full, Some("APT")), keys("101 MAIN ST", "4"));
        assert_eq!(parsed(full, Some("APT 5")), None);
    }

    #[test]
    fn blank_or_conflicting_unit_column() {
        let full = "101 MAIN ST APT 4";
        assert_eq!(parsed(full, Some(" ")), keys("101 MAIN ST", "4"));
        assert_eq!(parsed(full, Some("5")), None);
    }
}
