//! The filter lists LightBrowser ships with, and where they are cached.

use serde::{Deserialize, Serialize};

/// One subscribable filter list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListSpec {
    /// Stable id, also the cache file name.
    pub id: &'static str,
    pub title: &'static str,
    pub url: &'static str,
    /// Enabled by default on a fresh profile.
    pub default_on: bool,
}

/// Default subscriptions: roughly what uBlock Origin enables out of the box.
pub const DEFAULT_LISTS: &[ListSpec] = &[
    ListSpec {
        id: "easylist",
        title: "EasyList",
        url: "https://easylist.to/easylist/easylist.txt",
        default_on: true,
    },
    ListSpec {
        id: "easyprivacy",
        title: "EasyPrivacy",
        url: "https://easylist.to/easylist/easyprivacy.txt",
        default_on: true,
    },
    ListSpec {
        id: "ublock-filters",
        title: "uBlock Origin — filters",
        url: "https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/filters.txt",
        default_on: true,
    },
    ListSpec {
        id: "ublock-privacy",
        title: "uBlock Origin — privacy",
        url: "https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/privacy.txt",
        default_on: true,
    },
    ListSpec {
        id: "ublock-badware",
        title: "uBlock Origin — badware risks",
        url: "https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/badware.txt",
        default_on: true,
    },
    ListSpec {
        id: "peter-lowe",
        title: "Peter Lowe's Ad and tracking servers",
        url: "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=adblockplus&showintro=0&mimetype=plaintext",
        default_on: true,
    },
    ListSpec {
        id: "easylist-cookie",
        title: "EasyList Cookie (banner removal)",
        url: "https://secure.fanboy.co.nz/fanboy-cookiemonster.txt",
        default_on: false,
    },
    ListSpec {
        id: "fanboy-annoyance",
        title: "Fanboy's Annoyances",
        url: "https://secure.fanboy.co.nz/fanboy-annoyance.txt",
        default_on: false,
    },
];

pub fn by_id(id: &str) -> Option<&'static ListSpec> {
    DEFAULT_LISTS.iter().find(|l| l.id == id)
}
