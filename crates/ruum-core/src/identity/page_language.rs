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

    /// The first language of an `Accept-Language` header that we have, else English. Browsers
    /// write their list in the order of the person's wishes, so the weights are not read.
    pub fn of_accept_language(header: Option<&str>) -> Self {
        header
            .unwrap_or_default()
            .split(',')
            .filter_map(|item| Self::of_tag(item.split(';').next().unwrap_or_default()))
            .next()
            .unwrap_or_default()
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
        ] {
            assert_eq!(
                PageLanguage::of_accept_language(header),
                language,
                "{header:?}"
            );
        }
    }
}
