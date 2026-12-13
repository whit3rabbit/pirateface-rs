//! Shared test setup: a Config pointed at local mock servers and temp folders.

#![allow(dead_code)]

use pirateface::Config;

pub fn config(api: &str, hf: &str, dir: &std::path::Path) -> Config {
    let mut c = Config::from_env().expect("config");
    c.api = api.trim_end_matches('/').into();
    c.hf_endpoint = hf.trim_end_matches('/').into();
    c.hf_token = None;
    c.cache_dir = dir.join("pf");
    c.hf_cache = dir.join("hub");
    c.hf_first = false;
    c.no_rescue = true;
    c.disabled = false;
    c.use_swarm = false;
    c
}
