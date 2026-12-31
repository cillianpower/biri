//! TEMPORARY: how many pixels each kind of pass draws, once a second, with NIRI_RENDER_STATS set.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Instant;

thread_local!(static S: RefCell<(Option<Instant>, BTreeMap<&'static str, (u64, f64, String)>)> = const { RefCell::new((None, BTreeMap::new())) });

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NIRI_RENDER_STATS").is_some())
}

pub fn add(kind: &'static str, pixels: f64, what: impl FnOnce() -> String) {
    if !on() {
        return;
    }
    S.with_borrow_mut(|(since, by)| {
        let e = by.entry(kind).or_default();
        e.0 += 1;
        e.1 += pixels / 1e6;
        e.2 = what();
        let start = *since.get_or_insert_with(Instant::now);
        let secs = start.elapsed().as_secs_f64();
        if secs >= 1. {
            let mut line = String::from("STATS");
            for (k, (n, mp, what)) in by.iter() {
                line += &format!(" | {k}: {:.0}/s {:.1} Mpx each ({what})", *n as f64 / secs, mp / *n as f64);
            }
            eprintln!("{line}");
            by.clear();
            *since = Some(Instant::now());
        }
    });
}
