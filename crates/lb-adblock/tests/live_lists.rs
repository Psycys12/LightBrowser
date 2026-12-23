//! Checks against the real filter lists. Ignored by default: it needs the
//! network and downloads several MB, which does not belong in a normal run.
//! Run with `cargo test -p lb-adblock --test live_lists -- --ignored`.

use lb_adblock::{Blocker, DEFAULT_LISTS};

#[test]
#[ignore = "needs network"]
fn real_lists_download_and_block() {
    let dir = std::env::temp_dir().join("lb-live-lists");
    let ids: Vec<String> = DEFAULT_LISTS
        .iter()
        .filter(|l| l.default_on)
        .map(|l| l.id.to_string())
        .collect();

    let blocker = Blocker::from_cache(&dir, &ids).expect("engine builds");
    let fetched = blocker.refresh_lists(&ids, true).expect("lists refresh");
    println!("fetched {fetched} of {} lists", ids.len());
    assert!(
        fetched >= 4,
        "expected most lists to download, got {fetched}"
    );

    // Things the seed list alone does not cover, so passing here proves the
    // downloaded rules really are in the engine.
    for (url, source, kind) in [
        (
            "https://ad.doubleclick.net/ddm/ad/x",
            "https://news.example.com/",
            "image",
        ),
        (
            "https://www.googletagmanager.com/gtm.js?id=GTM-X",
            "https://shop.example.com/",
            "script",
        ),
        (
            "https://static.ads-twitter.com/uwt.js",
            "https://blog.example.com/",
            "script",
        ),
    ] {
        assert!(
            blocker.check(url, source, kind).is_block(),
            "should have blocked {url}"
        );
    }

    // …and real pages must still load.
    for (url, source, kind) in [
        ("https://en.wikipedia.org/wiki/Rust", "", "document"),
        (
            "https://cdn.jsdelivr.net/npm/vue/dist/vue.js",
            "https://app.example.com/",
            "script",
        ),
        (
            "https://fonts.gstatic.com/s/roboto/v30/font.woff2",
            "https://site.example.com/",
            "font",
        ),
    ] {
        assert!(
            !blocker.check(url, source, kind).is_block(),
            "should NOT have blocked {url}"
        );
    }

    let cosmetics = blocker.cosmetics_for("https://www.example.com/");
    println!(
        "{} cosmetic selectors for example.com",
        cosmetics.hide_selectors.len()
    );
}
