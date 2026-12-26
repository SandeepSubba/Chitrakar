//! What each CSS variable stands for on each element of an SVG, worked out
//! as a browser works it out: the sheets' rules by their selectors, their
//! weight and their order, a style of the element's own, and what is said
//! round it — through the `<use>` that places it, for a part of a symbol.
//!
//! The reader underneath knows no variables and few selectors, and guesses
//! at what a sheet meant (by the first said, by the last, by the name of the
//! selector) were each right for some drawings and wrong for others.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use usvg::roxmltree::{Document, Node, NodeId};

/// How many steps the selectors may take in all, and what is asked of them
/// after; how far a variable may be named by another, how many bytes may be
/// made of them, and how many rules may lie in rules.
const STEPS_MOST: usize = 40_000_000;
const ASKED_MOST: usize = 2_000_000;
const DEEP_MOST: usize = 32;
const MADE_MOST: usize = 16 << 20;
const NESTED_MOST: usize = 8;
/// The properties a drawing is drawn by. (No other is worth saying on each
/// element: a small sheet of thousands of made-up ones was a minute's work.)
const KNOWN: [&str; 71] = [
    "alignment-baseline",
    "background-color",
    "baseline-shift",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "cx",
    "cy",
    "d",
    "direction",
    "display",
    "dominant-baseline",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flood-color",
    "flood-opacity",
    "font",
    "font-family",
    "font-kerning",
    "font-size",
    "font-size-adjust",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-variation-settings",
    "font-weight",
    "height",
    "image-rendering",
    "isolation",
    "kerning",
    "letter-spacing",
    "lighting-color",
    "marker",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask",
    "mask-type",
    "mix-blend-mode",
    "opacity",
    "overflow",
    "paint-order",
    "r",
    "rx",
    "ry",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-decoration",
    "text-rendering",
    "transform",
    "transform-origin",
    "visibility",
    "width",
    "word-spacing",
    "writing-mode",
    "x",
    "y",
];

/// The longest selector made of one rule in another.
const SELECTOR_MOST: usize = 16384;

struct Said {
    name: String,
    value: Rc<str>,
    important: bool,
}

struct Rule {
    selectors: Vec<Complex>,
    said: Vec<Said>,
    /// Within a `@layer`, which gives way to what is in none.
    layered: bool,
}

/// How a rule weighs against another: outside a layer, by its selector, by
/// its place.
type Weight = (bool, u32, usize);

/// Rules that lie on one element, lightest first: how each weighs, and
/// which it is.
type Lying = Rc<Vec<(Weight, usize)>>;

/// What the rules on an element say of each property, the least first, with
/// where each stands among all they say: made once for all the elements that
/// the same rules lie on.
struct Sayings {
    all: HashMap<String, Vec<(bool, usize, Rc<str>)>>,
    /// Those some rule gives by a variable, and their parts, in the order
    /// they weigh: each with its values from the heaviest down.
    given: Vec<Given>,
}

/// A property, and its values with whether each is important.
pub(crate) type Given = (String, Vec<(bool, Rc<str>)>);

type Saying = Rc<Sayings>;

/// A variable, by its place among those said anywhere, on an element.
type Asked = (NodeId, u32);

pub(crate) struct Cascade<'a, 'i> {
    doc: &'a Document<'i>,
    rules: Vec<Rule>,
    by_id: HashMap<String, Vec<(usize, usize)>>,
    by_class: HashMap<String, Vec<(usize, usize)>>,
    by_type: HashMap<String, Vec<(usize, usize)>>,
    by_none: Vec<(usize, usize)>,
    /// The first `<use>` of each id.
    uses: HashMap<&'a str, Node<'a, 'i>>,
    places: OnceCell<HashMap<NodeId, [usize; 4]>>,
    lying: RefCell<HashMap<NodeId, Lying>>,
    saying: RefCell<HashMap<Vec<usize>, Saying>>,
    said_on: RefCell<HashMap<NodeId, Saying>>,
    /// The variables said anywhere.
    names: HashMap<String, u32>,
    /// What each element's own style says of them.
    own: HashMap<NodeId, Vec<Said>>,
    known: RefCell<HashMap<Asked, Option<Rc<str>>>>,
    asking: RefCell<HashSet<Asked>>,
    /// Those found to be asked for by themselves.
    looped: RefCell<HashSet<Asked>>,
    steps: Cell<usize>,
    questions: Cell<usize>,
    made: Cell<usize>,
    /// The properties some rule gives a value with a variable in it.
    pub(crate) asked: HashSet<String>,
}

impl<'a, 'i> Cascade<'a, 'i> {
    pub(crate) fn new(doc: &'a Document<'i>, sheets: &[&str]) -> Self {
        Self::of(doc, sheets, &[])
    }

    /// The same, of the properties `also` too, by a variable or not.
    pub(crate) fn of(doc: &'a Document<'i>, sheets: &[&str], also: &[&str]) -> Self {
        let wide = page_size(doc);
        let mut rules = Vec::new();
        for css in sheets {
            read(&bare(css), None, false, 0, wide, &mut rules);
        }
        let mut asked: HashSet<String> = rules
            .iter()
            .flat_map(|r| &r.said)
            .filter(|s| KNOWN.contains(&s.name.as_str()) && crate::svg_css::asks(&s.value))
            .map(|s| s.name.clone())
            .chain(also.iter().map(|n| n.to_string()))
            .collect();
        for group in TOGETHER {
            if group.iter().any(|n| asked.contains(*n)) {
                asked.extend(group.iter().map(|n| n.to_string()));
            }
        }
        rules.retain(|r| {
            let says = |s: &Said| s.name.starts_with("--") || asked.contains(&s.name);
            r.said.iter().any(says)
        });
        let mut all = Cascade {
            doc,
            rules: Vec::new(),
            by_id: HashMap::new(),
            by_class: HashMap::new(),
            by_type: HashMap::new(),
            by_none: Vec::new(),
            uses: HashMap::new(),
            places: OnceCell::new(),
            lying: Default::default(),
            saying: Default::default(),
            said_on: Default::default(),
            names: HashMap::new(),
            own: HashMap::new(),
            known: Default::default(),
            asking: Default::default(),
            looped: Default::default(),
            steps: Cell::new(STEPS_MOST),
            questions: Cell::new(ASKED_MOST),
            made: Cell::new(MADE_MOST),
            asked,
        };
        for (r, rule) in rules.iter().enumerate() {
            for (s, selector) in rule.selectors.iter().enumerate() {
                let Some((last, _)) = selector.parts.last() else {
                    continue;
                };
                let at = (r, s);
                let of = |f: fn(&Simple) -> Option<&String>| last.iter().find_map(f).cloned();
                if let Some(id) = of(|s| match s {
                    Simple::Id(v) => Some(v),
                    _ => None,
                }) {
                    all.by_id.entry(id).or_default().push(at);
                } else if let Some(class) = of(|s| match s {
                    Simple::Class(v) => Some(v),
                    _ => None,
                }) {
                    all.by_class.entry(class).or_default().push(at);
                } else if let Some(tag) = of(|s| match s {
                    Simple::Type(v) => Some(v),
                    _ => None,
                }) {
                    all.by_type.entry(tag).or_default().push(at);
                } else {
                    all.by_none.push(at);
                }
            }
        }
        for n in doc.descendants() {
            let Some(style) = n.attribute("style").filter(|s| s.contains("--")) else {
                continue;
            };
            let mut said = declarations(&bare(style));
            said.retain(|s| s.name.starts_with("--"));
            if !said.is_empty() {
                all.own.insert(n.id(), said);
            }
        }
        for said in rules
            .iter()
            .flat_map(|r| &r.said)
            .chain(all.own.values().flatten())
            .filter(|s| s.name.starts_with("--"))
        {
            let next = all.names.len() as u32;
            all.names.entry(said.name.clone()).or_insert(next);
        }
        all.rules = rules;
        for n in doc.descendants().filter(|n| n.has_tag_name("use")) {
            let to = n
                .attribute("href")
                .or_else(|| n.attribute(("http://www.w3.org/1999/xlink", "href")));
            if let Some(id) = to.and_then(|t| t.trim().strip_prefix('#')) {
                all.uses.entry(id).or_insert(n);
            }
        }
        all
    }

    /// Whether every variable is the page's: said on its root, and nowhere
    /// else. (Or it was too much to tell.)
    pub(crate) fn of_the_page(&self) -> bool {
        let root = self.doc.root_element();
        let says = |n: Node<'a, 'i>| {
            self.own.contains_key(&n.id())
                || self.lying(n).iter().any(|(_, r)| {
                    let said = &self.rules[*r].said;
                    said.iter().any(|s| s.name.starts_with("--"))
                })
        };
        let elsewhere = self
            .doc
            .descendants()
            .filter(|n| n.is_element() && *n != root)
            .any(says);
        !elsewhere || self.spent()
    }

    /// The families `n` is given itself: by its own style, by a sheet or by
    /// its attribute.
    pub(crate) fn family(&self, n: Node<'a, 'i>) -> Option<String> {
        let is = |name: &str| matches!(name, "font-family" | "font");
        let styled = n.attribute("style").and_then(|css| {
            let said = declarations(&bare(css));
            said.into_iter().rfind(|s| is(&s.name))
        });
        if let Some(said) = styled {
            return Some(said.value.to_string());
        }
        let given = self.given(n);
        if let Some((_, value)) = given
            .iter()
            .rfind(|(name, _)| is(name))
            .and_then(|(_, values)| values.first())
        {
            return crate::svg_css::with_variables(value, &|v| {
                self.variable(n, v).map(|v| v.to_string())
            });
        }
        n.attribute("font-family").map(str::to_string)
    }

    /// Whether the selectors took more than they may.
    fn spent(&self) -> bool {
        self.steps.get() == 0
    }

    /// What a variable stands for on `n`.
    pub(crate) fn variable(&self, n: Node<'a, 'i>, name: &str) -> Option<Rc<str>> {
        let id = *self.names.get(name)?;
        let mut passed: Vec<NodeId> = Vec::new();
        let mut found = None;
        let (mut at, mut hops) = (Some(n), 0usize);
        while let Some(up) = at {
            if !self.one_more() {
                return None;
            }
            if let Some(known) = self.known.borrow().get(&(up.id(), id)) {
                found = known.clone();
                break;
            }
            passed.push(up.id());
            match self.said(up, name) {
                Some(v) if ["inherit", "unset", "revert", "revert-layer"].contains(&&*word(&v)) => {
                }
                Some(v) if word(&v) == "initial" => break,
                Some(v) => {
                    found = self.settled(up, id, v);
                    break;
                }
                None => {}
            }
            at = self.round(up, &mut hops);
        }
        let mut known = self.known.borrow_mut();
        for on in passed {
            known.insert((on, id), found.clone());
        }
        found
    }

    /// What `n` takes from what is round it: its parent, or, a part of a
    /// drawing kept to be placed, the first place it is put.
    fn round(&self, n: Node<'a, 'i>, hops: &mut usize) -> Option<Node<'a, 'i>> {
        let kept = || {
            n.has_tag_name("symbol")
                || n.ancestors()
                    .skip(1)
                    .any(|a| a.has_tag_name("defs") || a.has_tag_name("symbol"))
        };
        if let Some(by) = n.attribute("id").and_then(|id| self.uses.get(id)) {
            if *hops < DEEP_MOST && kept() {
                *hops += 1;
                return Some(*by);
            }
        }
        n.parent_element()
    }

    /// A variable's value with those it names in place of their names, as
    /// they stand where it is said.
    fn settled(&self, n: Node<'a, 'i>, name: u32, value: Rc<str>) -> Option<Rc<str>> {
        if !crate::svg_css::asks(&value) {
            return Some(value);
        }
        let key = (n.id(), name);
        if self.asking.borrow().len() >= DEEP_MOST {
            return None;
        }
        if !self.asking.borrow_mut().insert(key) {
            self.looped.borrow_mut().insert(key);
            return None;
        }
        let made =
            crate::svg_css::with_variables(&value, &|v| self.variable(n, v).map(|v| v.to_string()));
        self.asking.borrow_mut().remove(&key);
        // (Nothing at all, whatever it says to take instead.)
        if self.looped.borrow_mut().remove(&key) {
            return None;
        }
        let made = made?;
        self.room_for(made.len()).then(|| made.into())
    }

    /// Whether one more thing may be asked.
    pub(crate) fn one_more(&self) -> bool {
        let left = self.questions.get();
        self.questions.set(left.saturating_sub(1));
        left > 0
    }

    /// A variable's value to be written out on `n`, while there is room.
    pub(crate) fn put_on(&self, n: Node<'a, 'i>, name: &str) -> Option<String> {
        let value = self.variable(n, name)?;
        self.room_for(work(&value)).then(|| value.to_string())
    }

    /// Whether so many bytes more may be made.
    pub(crate) fn room_for(&self, bytes: usize) -> bool {
        let left = self.made.get().checked_sub(bytes);
        self.made.set(left.unwrap_or(0));
        left.is_some()
    }

    /// What is said of a variable, or of a property, on `n` itself: by the
    /// heaviest rule, or by its own style.
    fn said(&self, n: Node<'a, 'i>, name: &str) -> Option<Rc<str>> {
        let of_rules = self.saying(n);
        let mut found = of_rules
            .all
            .get(name)
            .and_then(|all| all.last())
            .map(|(important, _, value)| (*important, value.clone()));
        for said in self.own.get(&n.id()).into_iter().flatten() {
            if said.name == name
                && (said.important || !found.as_ref().is_some_and(|(kept, _)| *kept))
            {
                found = Some((said.important, said.value.clone()));
            }
        }
        found.map(|(_, v)| v)
    }

    /// What the sheets say on `n` of the properties some rule gives by a
    /// variable (`Sayings::given`).
    pub(crate) fn given(&self, n: Node<'a, 'i>) -> impl std::ops::Deref<Target = [Given]> {
        struct Of(Saying);
        impl std::ops::Deref for Of {
            type Target = [Given];
            fn deref(&self) -> &[Given] {
                &self.0.given
            }
        }
        Of(self.saying(n))
    }

    fn saying(&self, n: Node<'a, 'i>) -> Saying {
        if let Some(known) = self.said_on.borrow().get(&n.id()) {
            return known.clone();
        }
        let by: Vec<usize> = self.lying(n).iter().map(|(_, r)| *r).collect();
        let known = self.saying.borrow().get(&by).cloned();
        let made = known.unwrap_or_else(|| {
            let mut all: HashMap<String, Vec<(bool, usize, Rc<str>)>> = HashMap::new();
            let said = by.iter().flat_map(|r| &self.rules[*r].said);
            for (at, said) in said.enumerate() {
                if !self.one_more() {
                    break;
                }
                let of = all.entry(said.name.clone()).or_default();
                of.push((said.important, at, said.value.clone()));
            }
            for of in all.values_mut() {
                of.sort_by_key(|(important, at, _)| (*important, *at));
            }
            let mut given: Vec<_> = all
                .iter()
                .filter(|(name, _)| self.asked.contains(*name))
                .collect();
            given.sort_by_key(|(_, of)| of.last().map(|(important, at, _)| (*important, *at)));
            let given = given
                .into_iter()
                .map(|(name, of)| {
                    let of = of.iter().rev().map(|(i, _, v)| (*i, v.clone()));
                    (name.clone(), of.collect())
                })
                .collect();
            let made: Saying = Rc::new(Sayings { all, given });
            self.saying.borrow_mut().insert(by, made.clone());
            made
        });
        self.said_on.borrow_mut().insert(n.id(), made.clone());
        made
    }

    fn lying(&self, n: Node<'a, 'i>) -> Lying {
        if let Some(known) = self.lying.borrow().get(&n.id()) {
            return known.clone();
        }
        let mut on: HashMap<usize, Weight> = HashMap::new();
        let mut look = |list: &[(usize, usize)]| {
            for &(r, s) in list {
                let rule = &self.rules[r];
                let selector = &rule.selectors[s];
                let weight = (!rule.layered, selector.weight, r);
                if on.get(&r).is_none_or(|w| *w < weight) && self.matches(selector, n) {
                    on.insert(r, weight);
                }
            }
        };
        if let Some(list) = n.attribute("id").and_then(|id| self.by_id.get(id)) {
            look(list);
        }
        for class in n.attribute("class").unwrap_or("").split_whitespace() {
            if let Some(list) = self.by_class.get(class) {
                look(list);
            }
        }
        if let Some(list) = self.by_type.get(n.tag_name().name()) {
            look(list);
        }
        look(&self.by_none);
        let mut on: Vec<(Weight, usize)> = on.into_iter().map(|(r, w)| (w, r)).collect();
        on.sort_unstable();
        let on = Rc::new(on);
        self.lying.borrow_mut().insert(n.id(), on.clone());
        on
    }

    fn matches(&self, selector: &Complex, n: Node<'a, 'i>) -> bool {
        self.matches_to(selector, selector.parts.len(), n, 0)
    }

    /// Whether `n` is what the first `len` parts of a selector pick.
    fn matches_to(&self, selector: &Complex, len: usize, n: Node<'a, 'i>, depth: usize) -> bool {
        let left = self.steps.get();
        if left == 0 || depth > 64 {
            return false;
        }
        self.steps.set(left - 1);
        let Some((compound, _)) = len.checked_sub(1).and_then(|i| selector.parts.get(i)) else {
            return true;
        };
        if !compound.iter().all(|s| self.is(s, n)) {
            return false;
        }
        if len == 1 {
            return true;
        }
        let before = len - 1;
        let next = |m: Node<'a, 'i>| self.matches_to(selector, before, m, depth + 1);
        match selector.parts[len - 1].1 {
            Joined::Within => {
                let mut up = n.parent_element();
                while let Some(m) = up {
                    if next(m) {
                        return true;
                    }
                    up = m.parent_element();
                }
                false
            }
            Joined::Child => n.parent_element().is_some_and(next),
            Joined::Beside => n.prev_sibling_element().is_some_and(next),
            Joined::After => {
                let mut by = n.prev_sibling_element();
                while let Some(m) = by {
                    if next(m) {
                        return true;
                    }
                    by = m.prev_sibling_element();
                }
                false
            }
        }
    }

    fn is(&self, simple: &Simple, n: Node<'a, 'i>) -> bool {
        match simple {
            Simple::Any => true,
            Simple::Never => false,
            Simple::Type(tag) => n.tag_name().name() == tag,
            Simple::Id(id) => n.attribute("id") == Some(id),
            Simple::Class(class) => n.attribute("class").is_some_and(|c| {
                let left = self.steps.get();
                self.steps.set(left.saturating_sub(c.len() / 8));
                c.split_whitespace().any(|c| c == class)
            }),
            Simple::Attribute(name, how, value) => n
                .attributes()
                .find(|a| a.name() == name)
                .is_some_and(|a| how.holds(a.value(), value)),
            Simple::Root => n == self.doc.root_element(),
            Simple::Empty => !n.children().any(|c| c.is_element() || c.is_text()),
            Simple::Alone(which) => self
                .places()
                .get(&n.id())
                .is_none_or(|p| p[*which] == 1 && p[*which + 1] == 1),
            Simple::Not(of) => !of.iter().any(|s| self.matches(s, n)) && !self.spent(),
            Simple::OneOf(of) => of.iter().any(|s| self.matches(s, n)),
            Simple::Place { a, b, which } => {
                let at = self.places().get(&n.id()).map_or(1, |p| p[*which]) as i64 - b;
                match a {
                    0 => at == 0,
                    a => at % a == 0 && at / a >= 0,
                }
            }
        }
    }

    /// Which child each element is, of all and of its kind, from the first
    /// and from the last.
    fn places(&self) -> &HashMap<NodeId, [usize; 4]> {
        self.places.get_or_init(|| {
            let mut all = HashMap::new();
            for parent in self.doc.descendants() {
                let children: Vec<_> = parent.children().filter(|c| c.is_element()).collect();
                let mut of: HashMap<&str, usize> = HashMap::new();
                for (k, c) in children.iter().enumerate() {
                    let nth = of.entry(c.tag_name().name()).or_insert(0);
                    *nth += 1;
                    all.insert(c.id(), [k + 1, children.len() - k, *nth, 0]);
                }
                for c in &children {
                    if let Some(p) = all.get_mut(&c.id()) {
                        p[3] = of[c.tag_name().name()] + 1 - p[2];
                    }
                }
            }
            all
        })
    }
}

/// How large a drawing is shown, for what its sheets ask of that.
pub(crate) fn page_size(doc: &Document) -> (f32, f32) {
    let root = doc.root_element();
    let boxed: Vec<f32> = root
        .attribute("viewBox")
        .unwrap_or("")
        .split([' ', ','])
        .filter_map(|v| v.parse().ok())
        .collect();
    let side = |name: &str, i: usize| {
        root.attribute(name)
            .and_then(length)
            .or(boxed.get(i).copied())
            .unwrap_or(1000.0)
    };
    (side("width", 2), side("height", 3))
}

/// A length in pixels, or `None` for one that goes by something else.
fn length(text: &str) -> Option<f32> {
    let text = text.trim();
    let at = text
        .rfind(|c: char| c.is_ascii_digit() || c == '.')
        .map_or(0, |i| i + 1);
    let by = match text[at..].trim() {
        "" | "px" => 1.0,
        "em" | "rem" => 16.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        _ => return None,
    };
    text[..at].trim().parse::<f32>().ok().map(|v| v * by)
}

/// Properties that one of them says all at once: what any is given by a
/// variable is weighed against what the rest are given.
const TOGETHER: [&[&str]; 2] = [
    &[
        "font",
        "font-size",
        "font-family",
        "font-weight",
        "font-style",
        "font-variant",
        "font-stretch",
    ],
    &["marker", "marker-start", "marker-mid", "marker-end"],
];

/// How much work the reader has in a value: a time over each of its words
/// that grows with the whole of it.
fn work(value: &str) -> usize {
    let words = value.bytes().filter(|b| matches!(b, b' ' | b',')).count();
    value.len() + words.saturating_mul(value.len()) / 32
}

fn word(value: &str) -> String {
    let v = value.trim();
    // (A long one is no word.)
    if v.len() > 16 {
        String::new()
    } else {
        v.to_ascii_lowercase()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Joined {
    Within,
    Child,
    Beside,
    After,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum How {
    There,
    Is,
    Word,
    Dashed,
    Starts,
    Ends,
    Holds,
}

impl How {
    fn holds(self, has: &str, value: &str) -> bool {
        match self {
            How::There => true,
            How::Is => has == value,
            How::Word => !value.is_empty() && has.split_whitespace().any(|w| w == value),
            How::Dashed => has
                .strip_prefix(value)
                .is_some_and(|r| r.is_empty() || r.starts_with('-')),
            How::Starts => !value.is_empty() && has.starts_with(value),
            How::Ends => !value.is_empty() && has.ends_with(value),
            How::Holds => !value.is_empty() && has.contains(value),
        }
    }
}

#[derive(Debug)]
enum Simple {
    Any,
    /// What is true of nothing in a drawing at rest: `:hover`, `::before`.
    Never,
    Type(String),
    Id(String),
    Class(String),
    Attribute(String, How, String),
    Root,
    Empty,
    /// Alone in what it is in, or of its kind there.
    Alone(usize),
    Not(Vec<Complex>),
    OneOf(Vec<Complex>),
    /// `a`n + `b`, of the places `places` keeps.
    Place {
        a: i64,
        b: i64,
        which: usize,
    },
}

#[derive(Debug)]
struct Complex {
    /// Each with how it is joined to the one before.
    parts: Vec<(Vec<Simple>, Joined)>,
    weight: u32,
}

const ID: u32 = 1 << 20;
const CLASS: u32 = 1 << 10;

/// CSS without its comments, but for what looks like one within quotes or
/// an address.
pub(crate) fn bare(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut kept = 0;
    let mut i = 0;
    let bytes = css.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            out.push_str(&css[kept..i]);
            out.push(' ');
            i = css[i + 2..].find("*/").map_or(css.len(), |at| i + 4 + at);
            kept = i;
        } else {
            i = past(css, i);
        }
    }
    out.push_str(&css[kept.min(css.len())..]);
    out
}

/// Past what stands at `i`: a byte, or the whole of a string, an address
/// or an escape.
fn past(css: &str, i: usize) -> usize {
    let bytes = css.as_bytes();
    let step = |i: usize| {
        let mut i = i + 1;
        while i < bytes.len() && !css.is_char_boundary(i) {
            i += 1;
        }
        i
    };
    match bytes[i] {
        b'\\' if i + 1 < bytes.len() => step(i + 1),
        q @ (b'"' | b'\'') => {
            let mut k = i + 1;
            while k < bytes.len() && bytes[k] != q {
                k += if bytes[k] == b'\\' { 2 } else { 1 };
            }
            let mut k = (k + 1).min(bytes.len());
            while !css.is_char_boundary(k) {
                k += 1;
            }
            k
        }
        b'(' if i >= 3 && bytes[i - 3..i].eq_ignore_ascii_case(b"url") => {
            let inside = css[i + 1..].trim_start();
            if inside.starts_with(['"', '\'']) {
                i + 1
            } else {
                css[i..].find(')').map_or(css.len(), |at| i + at)
            }
        }
        _ => step(i),
    }
}

/// Where the first of `to` stands in no brackets of its own.
fn until(css: &str, from: usize, to: &[u8]) -> usize {
    let bytes = css.as_bytes();
    let (mut i, mut deep) = (from, 0usize);
    while i < bytes.len() {
        let c = bytes[i];
        if deep == 0 && to.contains(&c) {
            return i;
        }
        match c {
            b'(' | b'[' | b'{' => deep += 1,
            b')' | b']' | b'}' => deep = deep.saturating_sub(1),
            _ => {}
        }
        i = past(css, i).max(i + 1);
    }
    css.len()
}

/// The rules of a sheet without comments, or of a block in one.
fn read(
    css: &str,
    within: Option<&str>,
    layered: bool,
    depth: usize,
    wide: (f32, f32),
    out: &mut Vec<Rule>,
) {
    if depth > NESTED_MOST {
        return;
    }
    let mut i = 0;
    while i < css.len() {
        let end = until(css, i, b"{;}");
        let head = css[i..end].trim();
        if css.as_bytes().get(end) != Some(&b'{') {
            i = end + 1;
            continue;
        }
        let close = until(css, end + 1, b"}");
        let body = &css[end + 1..close];
        i = close + 1;
        // (What an XML file wraps a sheet in is passed over.)
        let head = head
            .trim_start_matches("<!--")
            .trim_start_matches("-->")
            .trim();
        if let Some(at) = head.strip_prefix('@') {
            let (what, asks) = at.split_at(at.find([' ', '(', '\t', '\n']).unwrap_or(at.len()));
            let (reads, layer) = match what.to_ascii_lowercase().as_str() {
                "media" => (on_a_screen(asks, wide, false), false),
                "supports" => (!asks.trim().to_ascii_lowercase().starts_with("not"), false),
                "layer" => (true, true),
                _ => (false, false),
            };
            if !reads {
                continue;
            }
            match within {
                // Within a rule, what it says is the rule's.
                Some(of) => rule(of, body, layered || layer, depth + 1, wide, out),
                None => read(body, None, layered || layer, depth + 1, wide, out),
            }
            continue;
        }
        let head = match within {
            None => head.to_string(),
            Some(of) => match within_it(of, head) {
                Some(head) => head,
                None => continue,
            },
        };
        rule(&head, body, layered, depth, wide, out);
    }
}

/// A rule in another's selector, or `None` for more than is read.
fn within_it(of: &str, head: &str) -> Option<String> {
    let parts = split(head, b',');
    let named = parts.len() + head.matches('&').count();
    if named.saturating_mul(of.len()) + head.len() > SELECTOR_MOST {
        return None;
    }
    let all = parts
        .iter()
        .map(|part| {
            let part = part.trim();
            if part.contains('&') {
                part.replace('&', &format!(":is({of})"))
            } else {
                format!(":is({of}) {part}")
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    Some(all)
}

/// One rule: what it says itself, and the rules in it.
fn rule(
    head: &str,
    body: &str,
    layered: bool,
    depth: usize,
    wide: (f32, f32),
    out: &mut Vec<Rule>,
) {
    if depth > NESTED_MOST {
        return;
    }
    let (own, inner) = parted(body);
    let said = declarations(&own);
    if !said.is_empty() {
        if let Some(selectors) = selectors(head, 0, false) {
            out.push(Rule {
                selectors,
                said,
                layered,
            });
        }
    }
    if !inner.trim().is_empty() {
        read(&inner, Some(head), layered, depth + 1, wide, out);
    }
}

/// What a rule says, and the rules in it, apart.
fn parted(body: &str) -> (String, String) {
    if !body.contains('{') {
        return (body.to_string(), String::new());
    }
    let (mut own, mut inner) = (String::new(), String::new());
    let mut i = 0;
    while i < body.len() {
        let end = until(body, i, b";{");
        // (A variable's value may be in braces.)
        if body.as_bytes().get(end) == Some(&b'{') && !body[i..end].trim_start().starts_with("--") {
            let close = until(body, end + 1, b"}");
            inner.push_str(&body[i..close]);
            inner.push('}');
            i = close + 1;
        } else {
            let end = until(body, i, b";");
            own.push_str(&body[i..end]);
            own.push(';');
            i = end + 1;
        }
    }
    (own, inner)
}

/// The declarations of a rule's body or of a `style`, comments out.
fn declarations(css: &str) -> Vec<Said> {
    split(css, b';')
        .into_iter()
        .filter_map(|one| {
            let (name, value) = one.split_once(':')?;
            let name = name.trim();
            if name.is_empty() || name.starts_with('@') {
                return None;
            }
            let name = match name.starts_with("--") {
                true => name.to_string(),
                false => name.to_ascii_lowercase(),
            };
            let value = value.trim();
            let (value, important) = match value.rsplit_once('!') {
                Some((v, i)) if i.trim().eq_ignore_ascii_case("important") => (v.trim_end(), true),
                _ => (value, false),
            };
            Some(Said {
                name,
                value: value.into(),
                important,
            })
        })
        .collect()
}

fn split(css: &str, at: u8) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut from = 0;
    loop {
        let end = until(css, from, &[at]);
        parts.push(&css[from..end]);
        if end >= css.len() {
            return parts;
        }
        from = end + 1;
    }
}

/// Whether what a `@media` asks is so of a picture of this size on a light
/// screen, and `otherwise` where it asks what is not known here.
pub(crate) fn on_a_screen(asks: &str, size: (f32, f32), otherwise: bool) -> bool {
    let asks = asks.split_whitespace().collect::<Vec<_>>().join(" ");
    let asks = asks.to_ascii_lowercase();
    let one = |one: &str| -> bool {
        let one = one.trim();
        let (not, one) = match one.strip_prefix("not ") {
            Some(rest) => (true, rest.trim()),
            None => (false, one),
        };
        let Some(of) = one.strip_prefix('(').and_then(|o| o.strip_suffix(')')) else {
            return match one {
                "all" | "screen" | "" => !not,
                "print" | "speech" | "aural" | "braille" | "embossed" | "tty" | "handheld"
                | "tv" | "projection" => not,
                _ => otherwise,
            };
        };
        feature(of, size).map_or(otherwise, |so| so != not)
    };
    asks.split(',').any(|part| {
        let part = part.trim();
        // (What is not so of a kind of screen and what it can do together.)
        let (not, part) = match part.strip_prefix("not ") {
            Some(rest) if rest.contains(" and ") => (true, rest),
            _ => (false, part.trim_start_matches("only ")),
        };
        let so = part.split(" or ").any(|any| any.split(" and ").all(one));
        so != not
    })
}

/// One thing asked of a screen, or `None` for what is not known here.
fn feature(of: &str, (wide, tall): (f32, f32)) -> Option<bool> {
    // `(width > 500px)`, and `(300px <= width <= 900px)`.
    if of.contains(['<', '>']) {
        let mut sides = Vec::new();
        let mut signs = Vec::new();
        let mut rest = of;
        while let Some(at) = rest.find(['<', '>']) {
            sides.push(&rest[..at]);
            let or_equal = rest[at + 1..].starts_with('=');
            signs.push((rest.as_bytes()[at] == b'<', or_equal));
            rest = &rest[at + 1 + usize::from(or_equal)..];
        }
        sides.push(rest);
        let side = |v: &str| match v.trim() {
            "width" => Some(wide),
            "height" => Some(tall),
            v => length(v),
        };
        let sides: Option<Vec<f32>> = sides.into_iter().map(side).collect();
        let so = |(p, (less, equal)): (&[f32], &(bool, bool))| {
            (*equal && p[0] == p[1]) || if *less { p[0] < p[1] } else { p[0] > p[1] }
        };
        return Some(sides?.windows(2).zip(&signs).all(so));
    }
    let (what, is) = of.split_once(':').unwrap_or((of, ""));
    let (what, is) = (what.trim(), is.trim());
    let dots = || {
        let number = is.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let number: f32 = number.trim().parse().ok()?;
        Some(if is.ends_with("dpi") {
            number / 96.0
        } else {
            number
        })
    };
    Some(match what {
        "prefers-color-scheme" => is == "light" || is.is_empty(),
        "forced-colors" | "inverted-colors" => is == "none",
        "min-width" => wide >= length(is)?,
        "max-width" => wide <= length(is)?,
        "min-height" => tall >= length(is)?,
        "max-height" => tall <= length(is)?,
        "orientation" => (is == "portrait") == (tall >= wide),
        "min-resolution" | "-webkit-min-device-pixel-ratio" => dots()? <= 1.0,
        "max-resolution" | "-webkit-max-device-pixel-ratio" => dots()? >= 1.0,
        // A screen as most are, with a mouse.
        "color" => true,
        "hover" | "any-hover" => is == "hover" || is.is_empty(),
        "pointer" | "any-pointer" => is == "fine" || is.is_empty(),
        "color-gamut" => is == "srgb" || is.is_empty(),
        "dynamic-range" | "video-dynamic-range" => is == "standard" || is.is_empty(),
        "monochrome" | "color-index" | "grid" => is == "0",
        "scripting" => is == "none",
        "display-mode" => is == "browser",
        "-ms-high-contrast" | "-ms-high-contrast-adjust" => false,
        what if what.starts_with("prefers-") => is == "no-preference",
        _ => return None,
    })
}

/// A list of selectors, or `None` for one that is none, which is a rule for
/// nothing. `forgiving`, those that are none are passed over.
fn selectors(list: &str, depth: usize, forgiving: bool) -> Option<Vec<Complex>> {
    if depth > NESTED_MOST {
        return None;
    }
    let mut out = Vec::new();
    for part in split(list, b',') {
        match complex(part, depth) {
            Some(one) => out.push(one),
            None if forgiving => {}
            None => return None,
        }
    }
    Some(out)
}

fn complex(text: &str, depth: usize) -> Option<Complex> {
    let text = text.trim();
    let mut parts: Vec<(Vec<Simple>, Joined)> = Vec::new();
    let mut weight = 0;
    let mut joined = Joined::Within;
    let mut i = 0;
    let mut waiting = false;
    while i < text.len() {
        let rest = &text[i..];
        let c = rest.chars().next()?;
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        if let Some(j) = match c {
            '>' => Some(Joined::Child),
            '+' => Some(Joined::Beside),
            '~' => Some(Joined::After),
            _ => None,
        } {
            if parts.is_empty() || waiting {
                return None;
            }
            joined = j;
            waiting = true;
            i += 1;
            continue;
        }
        let (compound, w, len) = compound(rest, depth)?;
        parts.push((compound, joined));
        weight += w;
        joined = Joined::Within;
        waiting = false;
        i += len;
    }
    (!parts.is_empty() && !waiting && parts.len() <= 64).then_some(Complex { parts, weight })
}

/// A name at the head of `text`, and how long it is there.
fn name(text: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = text.char_indices().peekable();
    let mut end = 0;
    while let Some(&(at, c)) = chars.peek() {
        if c == '\\' {
            chars.next();
            let mut hex = String::new();
            while hex.len() < 6 {
                match chars.peek() {
                    Some(&(_, h)) if h.is_ascii_hexdigit() => {
                        hex.push(h);
                        chars.next();
                    }
                    _ => break,
                }
            }
            if hex.is_empty() {
                out.push(chars.next()?.1);
            } else {
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                chars.next_if(|(_, c)| c.is_whitespace());
            }
        } else if c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
            out.push(c);
            chars.next();
        } else {
            end = at;
            break;
        }
        end = chars.peek().map_or(text.len(), |(at, _)| *at);
    }
    (!out.is_empty()).then_some((out, end))
}

/// What stands together at the head of `text`: its parts, their weight, and
/// how long it is.
fn compound(text: &str, depth: usize) -> Option<(Vec<Simple>, u32, usize)> {
    let mut out = Vec::new();
    let (mut weight, mut i) = (0, 0);
    while let Some(c) = text[i..].chars().next() {
        match c {
            '#' | '.' => {
                let (said, len) = name(&text[i + 1..])?;
                i += 1 + len;
                if c == '#' {
                    weight += ID;
                    out.push(Simple::Id(said));
                } else {
                    weight += CLASS;
                    out.push(Simple::Class(said));
                }
            }
            '[' => {
                let end = until(text, i + 1, b"]");
                out.push(attribute(text.get(i + 1..end)?)?);
                weight += CLASS;
                i = end + 1;
            }
            ':' => {
                let (one, w, len) = pseudo(&text[i..], depth)?;
                out.push(one);
                weight += w;
                i += len;
            }
            '*' if out.is_empty() => {
                out.push(Simple::Any);
                i += 1;
            }
            // (Whose name it is does not matter: a drawing has one kind.)
            '|' if out.len() <= 1 && !text[i + 1..].starts_with('=') => {
                out.clear();
                weight = 0;
                i += 1;
            }
            c if out.is_empty() && (c.is_alphanumeric() || "-_\\".contains(c) || !c.is_ascii()) => {
                let (said, len) = name(&text[i..])?;
                out.push(Simple::Type(said));
                weight += 1;
                i += len;
            }
            c if c.is_whitespace() || matches!(c, '>' | '+' | '~') => break,
            _ => return None,
        }
        if i >= text.len() {
            break;
        }
    }
    (!out.is_empty()).then_some((out, weight, i))
}

fn attribute(inside: &str) -> Option<Simple> {
    let inside = inside.trim();
    let Some(at) = inside.find('=') else {
        let (_, own) = inside.rsplit_once('|').unwrap_or(("", inside));
        return Some(Simple::Attribute(name(own)?.0, How::There, String::new()));
    };
    let (head, value) = (&inside[..at], inside[at + 1..].trim());
    let (head, how) = match head.chars().last()? {
        '~' => (&head[..head.len() - 1], How::Word),
        '|' => (&head[..head.len() - 1], How::Dashed),
        '^' => (&head[..head.len() - 1], How::Starts),
        '$' => (&head[..head.len() - 1], How::Ends),
        '*' => (&head[..head.len() - 1], How::Holds),
        _ => (head, How::Is),
    };
    let own = head.trim().rsplit('|').next()?;
    let value = match value.chars().next() {
        Some(q @ ('"' | '\'')) => value[1..].split(q).next()?.to_string(),
        Some(_) => name(value)?.0,
        None => return None,
    };
    Some(Simple::Attribute(name(own)?.0, how, value))
}

fn pseudo(text: &str, depth: usize) -> Option<(Simple, u32, usize)> {
    let element = text.starts_with("::");
    let from = if element { 2 } else { 1 };
    let (said, len) = name(&text[from..])?;
    let said = said.to_ascii_lowercase();
    let mut end = from + len;
    let mut inside = None;
    if text[end..].starts_with('(') {
        let close = until(text, end + 1, b")");
        inside = Some(text.get(end + 1..close)?);
        end = (close + 1).min(text.len());
    }
    if element {
        return Some((Simple::Never, 1, end));
    }
    let place = |of: &str, which: usize| -> Option<Simple> {
        let (a, b) = nth(of)?;
        Some(Simple::Place { a, b, which })
    };
    let (one, weight) = match (said.as_str(), inside) {
        ("root", None) => (Simple::Root, CLASS),
        ("empty", None) => (Simple::Empty, CLASS),
        ("only-child", None) => (Simple::Alone(0), CLASS),
        ("only-of-type", None) => (Simple::Alone(2), CLASS),
        ("first-child", None) => (place("1", 0)?, CLASS),
        ("last-child", None) => (place("1", 1)?, CLASS),
        ("first-of-type", None) => (place("1", 2)?, CLASS),
        ("last-of-type", None) => (place("1", 3)?, CLASS),
        ("nth-child", Some(of)) => (place(of, 0)?, CLASS),
        ("nth-last-child", Some(of)) => (place(of, 1)?, CLASS),
        ("nth-of-type", Some(of)) => (place(of, 2)?, CLASS),
        ("nth-last-of-type", Some(of)) => (place(of, 3)?, CLASS),
        ("not", Some(of)) => {
            let of = selectors(of, depth + 1, false)?;
            let weight = of.iter().map(|s| s.weight).max()?;
            (Simple::Not(of), weight)
        }
        ("is" | "matches" | "-webkit-any", Some(of)) => {
            let of = selectors(of, depth + 1, true)?;
            let weight = of.iter().map(|s| s.weight).max().unwrap_or(0);
            (Simple::OneOf(of), weight)
        }
        ("where", Some(of)) => (Simple::OneOf(selectors(of, depth + 1, true)?), 0),
        ("before" | "after" | "first-line" | "first-letter", None) => (Simple::Never, 1),
        (
            "hover" | "active" | "focus" | "focus-within" | "focus-visible" | "visited" | "target"
            | "checked" | "disabled" | "enabled" | "host" | "link" | "any-link" | "defined"
            | "modal" | "fullscreen" | "scope",
            None,
        )
        | ("lang" | "dir" | "host" | "host-context" | "has" | "state", Some(_)) => {
            (Simple::Never, CLASS)
        }
        _ => return None,
    };
    Some((one, weight, end))
}

/// `2n+1`, `odd`, `3`.
fn nth(text: &str) -> Option<(i64, i64)> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    match text.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let number = |t: &str| t.strip_prefix('+').unwrap_or(t).parse::<i32>().ok();
    let Some((a, b)) = text.split_once('n') else {
        return Some((0, number(&text)? as i64));
    };
    let a = match a {
        "" | "+" => 1,
        "-" => -1,
        a => number(a)?,
    };
    let b = if b.is_empty() { 0 } else { number(b)? };
    Some((a as i64, b as i64))
}
