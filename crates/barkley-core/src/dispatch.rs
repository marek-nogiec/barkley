use std::cmp::Reverse;
use std::sync::Arc;

use crate::matcher::Matcher;
use crate::plugin::{Item, Node, Plugin, Query, View, ViewRequest};

pub const MAX_RESULTS: usize = 9;

/// Routes a query to plugins, runs them in parallel, merges and ranks results.
#[derive(Default)]
pub struct Dispatcher {
    plugins: Vec<Arc<dyn Plugin>>,
}

impl Dispatcher {
    pub fn new(plugins: Vec<Arc<dyn Plugin>>) -> Self {
        Self { plugins }
    }

    pub fn plugins(&self) -> &[Arc<dyn Plugin>] {
        &self.plugins
    }

    pub fn plugin(&self, id: &str) -> Option<Arc<dyn Plugin>> {
        self.plugins.iter().find(|p| p.id() == id).cloned()
    }

    /// The plugin that owns `keyword` (keywords are unique, see `load_all`).
    pub fn by_keyword(&self, keyword: &str) -> Option<&Arc<dyn Plugin>> {
        self.plugins.iter().find(|p| p.keyword() == Some(keyword))
    }

    /// The view for what's typed in the search field.
    pub fn search(&self, raw: &str) -> View {
        let q = Query::parse(raw);
        if q.text().is_empty() {
            return View::default();
        }

        // A bare keyword ("audio", no trailing space) already selects its plugin.
        let q = match &q.keyword {
            None if self.plugins.iter().any(|p| p.keyword() == Some(q.args.as_str())) => {
                Query { keyword: Some(q.args.clone()), args: String::new(), ..q }
            }
            _ => q,
        };

        let keyworded: Vec<_> = match q.keyword.as_deref() {
            Some(kw) => self.plugins.iter().filter(|p| p.keyword() == Some(kw)).cloned().collect(),
            None => Vec::new(),
        };

        let (mut view, needle) = if !keyworded.is_empty() {
            (merge(run_parallel(&keyworded, &ViewRequest::query(&q.args))), q.args.as_str())
        } else {
            let req = ViewRequest::query(q.text());
            let general: Vec<_> =
                self.plugins.iter().filter(|p| p.keyword().is_none() && !p.is_fallback()).cloned().collect();
            let mut view = merge(run_parallel(&general, &req));
            if view.is_empty() {
                let fallbacks: Vec<_> = self.plugins.iter().filter(|p| p.is_fallback()).cloned().collect();
                view = merge(run_parallel(&fallbacks, &req));
            }
            (view, q.text())
        };

        if let Some(items) = view.items_mut() {
            rank(items, needle);
            items.truncate(keyworded.iter().map(|p| p.max_results()).max().unwrap_or(MAX_RESULTS));
        }
        view
    }

    /// The view for `text` typed while the input is pinned to `keyword`, in `modes`.
    pub fn pinned(&self, keyword: &str, modes: &[String], text: &str) -> View {
        let Some(plugin) = self.by_keyword(keyword) else { return View::default() };
        let mut view = plugin.view(&ViewRequest { modes: modes.to_vec(), ..ViewRequest::query(text.trim()) });
        if let Some(items) = view.items_mut() {
            rank(items, text.trim());
            items.truncate(plugin.max_results());
        }
        view
    }

    /// The view of plugin `plugin_id` for input that belongs to its `scope`.
    /// `req` for plugin `plugin_id` (its `scope` set): what the scope shows.
    pub fn scoped(&self, plugin_id: &str, req: &ViewRequest) -> View {
        let Some(plugin) = self.plugin(plugin_id) else {
            return View::error("Plugin isn't loaded", plugin_id);
        };
        let mut view = plugin.view(req);
        if let Some(items) = view.items_mut() {
            rank(items, &req.query);
        }
        view
    }
}

fn run_parallel(plugins: &[Arc<dyn Plugin>], req: &ViewRequest) -> Vec<View> {
    match plugins {
        [] => Vec::new(),
        [only] => vec![only.view(req)],
        many => std::thread::scope(|s| {
            let handles: Vec<_> = many.iter().map(|p| s.spawn(move || p.view(req))).collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        }),
    }
}

/// One plugin's view as is; several: their rows in one list, plus the first
/// non-list content (other regions can't be shared).
fn merge(mut views: Vec<View>) -> View {
    if views.len() <= 1 {
        return views.pop().unwrap_or_default();
    }
    let mut merged = View::default();
    let mut items = Vec::new();
    for view in views {
        let list = matches!(view.below, None | Some(Node::List(_)));
        if merged.above.is_none() {
            merged.above = view.above.clone();
        }
        if list {
            items.extend(view.into_items());
        } else if merged.below.is_none() {
            merged.below = view.below;
        }
    }
    // Rows win over another plugin's custom view, so none are dropped silently.
    if !items.is_empty() {
        merged.below = Some(Node::List(items));
    }
    merged
}

/// Sort by plugin score desc; ties broken by fuzzy match of the title against
/// the query. Stable, so plugin order survives full ties.
fn rank(items: &mut Vec<Item>, needle: &str) {
    let mut m = Matcher::default();
    let mut keyed: Vec<_> =
        items.drain(..).map(|it| ((it.score, m.score(needle, &it.title).unwrap_or(0)), it)).collect();
    keyed.sort_by_key(|(k, _)| Reverse(*k));
    items.extend(keyed.into_iter().map(|(_, it)| it));
    group(items);
}

/// Pull rows of one group together, groups in the order their best row
/// ranked, each group's header row first. Stable, so rank order holds
/// inside a group.
fn group(items: &mut [Item]) {
    let mut order: Vec<Option<String>> = Vec::new();
    for it in items.iter() {
        if !order.contains(&it.group) {
            order.push(it.group.clone());
        }
    }
    // A group's header row leads it, however it ranked.
    items.sort_by_key(|it| (order.iter().position(|g| *g == it.group), !it.header));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{Action, Event};

    struct Fixed {
        id: &'static str,
        keyword: Option<&'static str>,
        fallback: bool,
        items: Vec<(&'static str, u32)>,
    }

    impl Plugin for Fixed {
        fn id(&self) -> &str {
            self.id
        }
        fn keyword(&self) -> Option<&str> {
            self.keyword
        }
        fn is_fallback(&self) -> bool {
            self.fallback
        }
        fn view(&self, req: &ViewRequest) -> View {
            if self.id == "chat" {
                return View {
                    above: Some(Node::Text {
                        text: format!("{:?} {:?} {}", req.event, req.scope, req.query),
                        style: Default::default(),
                        align: Default::default(),
                        markdown: false,
                        selectable: false,
                    }),
                    ..View::default()
                };
            }
            View::list(self.items.iter().map(|(t, s)| Item::new(*t, self.id, Action::Nothing).with_score(*s)).collect())
        }
    }

    fn p(
        id: &'static str,
        keyword: Option<&'static str>,
        fallback: bool,
        items: Vec<(&'static str, u32)>,
    ) -> Arc<dyn Plugin> {
        Arc::new(Fixed { id, keyword, fallback, items })
    }

    fn titles(view: &View) -> Vec<&str> {
        view.items().iter().map(|i| i.title.as_str()).collect()
    }

    #[test]
    fn ranking_keeps_groups_together() {
        let it = |t: &str, g: &str, score| {
            let mut i = Item::new(t, "", Action::Nothing).with_score(score);
            i.group = Some(g.into());
            i
        };
        let mut items = vec![it("a1", "a", 5), it("b1", "b", 9), it("a2", "a", 7), it("b2", "b", 1)];
        rank(&mut items, "");
        let got: Vec<_> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(got, ["b1", "b2", "a2", "a1"]);
    }

    #[test]
    fn keyword_routes_to_single_plugin() {
        let d = Dispatcher::new(vec![
            p("kw", Some("g"), false, vec![("kw-item", 1)]),
            p("general", None, false, vec![("general-item", 100)]),
        ]);
        assert_eq!(titles(&d.search("g foo")), ["kw-item"]);
    }

    #[test]
    fn bare_keyword_routes_to_plugin() {
        let d = Dispatcher::new(vec![
            p("audio", Some("audio"), false, vec![("device", 1)]),
            p("general", None, false, vec![("general-item", 1)]),
        ]);
        assert_eq!(titles(&d.search("audio")), ["device"]);
        assert_eq!(titles(&d.search("audi")), ["general-item"]);
    }

    #[test]
    fn pinned_asks_only_that_plugin() {
        let d = Dispatcher::new(vec![
            p("kw", Some("g"), false, vec![("kw-item", 1)]),
            p("general", None, false, vec![("general-item", 100)]),
        ]);
        assert_eq!(titles(&d.pinned("g", &["m".into()], "foo")), ["kw-item"]);
        assert!(d.pinned("zz", &[], "foo").is_empty());
    }

    #[test]
    fn unknown_keyword_goes_to_general_plugins() {
        let d = Dispatcher::new(vec![
            p("kw", Some("g"), false, vec![("kw-item", 1)]),
            p("general", None, false, vec![("general-item", 1)]),
        ]);
        assert_eq!(titles(&d.search("x foo")), ["general-item"]);
    }

    #[test]
    fn fallback_only_when_nothing_else_matched() {
        let d = Dispatcher::new(vec![p("fb", Some("g"), true, vec![("fallback", 1)]), p("empty", None, false, vec![])]);
        assert_eq!(titles(&d.search("anything")), ["fallback"]);

        let d = Dispatcher::new(vec![
            p("fb", Some("g"), true, vec![("fallback", 1)]),
            p("general", None, false, vec![("hit", 1)]),
        ]);
        assert_eq!(titles(&d.search("anything")), ["hit"]);
    }

    #[test]
    fn merges_and_sorts_by_score_desc() {
        let d = Dispatcher::new(vec![
            p("a", None, false, vec![("low", 10), ("high", 90)]),
            p("b", None, false, vec![("mid", 50)]),
        ]);
        assert_eq!(titles(&d.search("q")), ["high", "mid", "low"]);
    }

    #[test]
    fn ties_broken_by_fuzzy_match() {
        let d = Dispatcher::new(vec![p("a", None, false, vec![("Zebra", 5), ("Safari", 5)])]);
        assert_eq!(titles(&d.search("saf")), ["Safari", "Zebra"]);
    }

    #[test]
    fn caps_results() {
        let many: Vec<_> = (0..20).map(|i| ("x", i)).collect();
        let d = Dispatcher::new(vec![p("a", None, false, many)]);
        assert_eq!(d.search("q").items().len(), MAX_RESULTS);
    }

    #[test]
    fn keyword_plugin_can_raise_the_cap() {
        struct Long(Option<&'static str>);
        impl Plugin for Long {
            fn id(&self) -> &str {
                "long"
            }
            fn keyword(&self) -> Option<&str> {
                self.0
            }
            fn max_results(&self) -> usize {
                15
            }
            fn view(&self, _: &ViewRequest) -> View {
                View::list((0..20).map(|_| Item::new("x", "", Action::Nothing)).collect())
            }
        }
        assert_eq!(Dispatcher::new(vec![Arc::new(Long(Some("l")))]).search("l q").items().len(), 15);
        // Without its keyword it shares the list with others.
        assert_eq!(Dispatcher::new(vec![Arc::new(Long(None))]).search("q").items().len(), MAX_RESULTS);
    }

    #[test]
    fn empty_query_returns_nothing() {
        let d = Dispatcher::new(vec![p("fb", None, true, vec![("fallback", 1)])]);
        assert!(d.search("   ").is_empty());
        assert!(d.search("   ").items().is_empty());
    }

    #[test]
    fn by_keyword_finds_the_owner() {
        let d = Dispatcher::new(vec![p("a", Some("g"), false, vec![]), p("chat", Some("cl"), false, vec![])]);
        assert_eq!(d.by_keyword("cl").map(|p| p.id()), Some("chat"));
        assert!(d.by_keyword("zz").is_none());
    }

    #[test]
    fn shared_keyword_merges_lists() {
        let d = Dispatcher::new(vec![
            p("a", Some("g"), false, vec![("low", 1)]),
            p("b", Some("g"), false, vec![("high", 9)]),
        ]);
        assert_eq!(titles(&d.search("g x")), ["high", "low"]);
    }

    #[test]
    fn keyword_plugin_view_passes_through() {
        let d = Dispatcher::new(vec![p("chat", Some("cl"), false, vec![])]);
        let v = d.search("cl hello");
        assert!(matches!(&v.above, Some(Node::Text { text, .. }) if text == "Query None hello"), "{v:?}");
        assert!(!v.is_empty());
    }

    #[test]
    fn scoped_requests_reach_the_plugin() {
        let d = Dispatcher::new(vec![p("chat", Some("cl"), false, vec![])]);
        let v = d.scoped(
            "chat",
            &ViewRequest {
                query: "hi".into(),
                scope: Some("c1".into()),
                event: Event::Submit,
                ..ViewRequest::default()
            },
        );
        assert!(matches!(&v.above, Some(Node::Text { text, .. }) if text == "Submit Some(\"c1\") hi"), "{v:?}");
        assert!(
            d.scoped("missing", &ViewRequest { scope: Some("c1".into()), ..ViewRequest::default() }).items()[0]
                .is_error
        );
    }
}
