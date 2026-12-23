//! Ad and tracker blocking for LightBrowser.
//!
//! Two halves, both driven by the same filter lists:
//!
//! * **Network blocking** — [`Blocker::check`] / [`Blocker::check_host`],
//!   called by the local filtering proxy before a connection is made.
//! * **Cosmetic filtering** — [`Blocker::cosmetics_for`] produces the CSS and
//!   script injected into each page to hide what did get through.

mod engine;
mod lists;

pub use engine::{Blocker, Cosmetics, Verdict};
pub use lists::{DEFAULT_LISTS, ListSpec, by_id};

/// Turn cosmetic rules into the JS that the shell injects at document start.
pub fn cosmetics_to_script(c: &Cosmetics) -> String {
    if c.hide_selectors.is_empty() && c.injected_script.is_empty() {
        return String::new();
    }
    let selectors: Vec<&str> = c.hide_selectors.iter().map(String::as_str).collect();
    let css = if selectors.is_empty() {
        String::new()
    } else {
        format!("{}{{display:none!important}}", selectors.join(","))
    };
    format!(
        r#"(function(){{
  const css = {css};
  if (css) {{
    const apply = () => {{
      const s = document.createElement('style');
      s.setAttribute('data-lb-cosmetic','1');
      s.textContent = css;
      (document.head || document.documentElement).appendChild(s);
    }};
    if (document.documentElement) apply();
    else document.addEventListener('DOMContentLoaded', apply, {{once:true}});
  }}
  {script}
}})();"#,
        css = serde_json::to_string(&css).unwrap_or_else(|_| "\"\"".into()),
        script = c.injected_script,
    )
}
