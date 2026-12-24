//! The language of the small pages that the servers write themselves during a sign-in (card
//! SIGN-IN, backlog A-32 and ET1-6): the page of a sign-in that did not work, at the API and at
//! the app gateway. Everything else that a person reads comes from the catalogues of the web UI.

use serde::{Deserialize, Serialize};

/// A language that these pages have. A tag of a request only ever picks one of these; it never
/// gets into a page, a cookie or an address itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageLanguage {
    #[default]
    En,
    Et,
}

impl PageLanguage {
    /// The language of a tag: `et` and `et-EE` are Estonian. `None` for a language we do not have.
    pub fn of_tag(tag: &str) -> Option<Self> {
        let primary = tag.trim().split('-').next().unwrap_or_default();
        [Self::En, Self::Et]
            .into_iter()
            .find(|l| primary.eq_ignore_ascii_case(l.tag()))
    }

    /// The language of an `Accept-Language` header that we have and that the person wants most,
    /// else English. The highest weight wins, then the order of the header. `q=0` refuses a
    /// language; an item whose weight is not a number from 0 to 1 does not count.
    pub fn of_accept_language(header: Option<&str>) -> Self {
        let mut best: Option<(f32, Self)> = None;
        for item in header.unwrap_or_default().split(',') {
            let (tag, parameters) = item.split_once(';').unwrap_or((item, ""));
            let weight = parameters
                .split(';')
                .filter_map(|p| p.split_once('='))
                .find(|(name, _)| name.trim().eq_ignore_ascii_case("q"))
                .map_or(Ok(1.0), |(_, q)| q.trim().parse::<f32>());
            if let (Some(language), Ok(weight)) = (Self::of_tag(tag), weight)
                && weight > best.map_or(0.0, |(w, _)| w)
                && weight <= 1.0
            {
                best = Some((weight, language));
            }
        }
        best.map(|(_, language)| language).unwrap_or_default()
    }

    /// The tag of the language, for `<html lang>` and `ui_locales`.
    pub fn tag(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Et => "et",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PageLanguage::{self, En, Et};

    #[test]
    fn only_a_language_of_ours_is_picked() {
        for (tag, language) in [
            ("et", Some(Et)),
            ("et-EE", Some(Et)),
            ("ET", Some(Et)),
            ("en-GB", Some(En)),
            ("etu", None),
            ("de", None),
            ("", None),
            ("et\"><script>", None),
        ] {
            assert_eq!(PageLanguage::of_tag(tag), language, "{tag:?}");
        }
        for (header, language) in [
            (None, En),
            (Some(""), En),
            (Some("et-EE,et;q=0.9,en;q=0.8"), Et),
            (Some("de, fr;q=0.9, et;q=0.8, en;q=0.7"), Et),
            (Some("en-US,en;q=0.9,et;q=0.8"), En),
            (Some("ru"), En),
            (Some("en;q=0, et;q=1"), Et),
            (Some("et;q=0.1, en;q=0.9"), En),
            (Some("en;q=0.1, et; Q=0.9"), Et),
            (Some("et;q=0.5, en;q=0.5"), Et),
            (Some("et;q=0"), En),
            (Some("et;q=nan, en;q=0.1"), En),
            (Some("en;q=0.5, et;q=7"), En),
            (Some("en;q=0.5, et;q=x"), En),
        ] {
            assert_eq!(
                PageLanguage::of_accept_language(header),
                language,
                "{header:?}"
            );
        }
    }
}
