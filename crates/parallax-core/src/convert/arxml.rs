//! Read-only AUTOSAR tree with parent-scoped named siblings and ordered unnamed content.
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Details of an ARXML that do not count as differences. All off by default:
/// the structure shows everything the file says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArxmlIgnore {
    /// `UUID` attributes, and the timestamp (`T`) and checksum (`S`) any element can carry.
    pub uuids: bool,
    /// `ADMIN-DATA` elements: language, document revisions and vendor data (`SDG`).
    pub admin_data: bool,
    /// XML comments.
    pub comments: bool,
    /// The order of lists that hold only references, which are matched by target instead.
    pub reference_order: bool,
}

impl ArxmlIgnore {
    pub fn any(self) -> bool {
        self != Self::default()
    }

    /// What is ignored, for a note: `UUIDs, timestamps and checksums; admin data`.
    pub fn describe(self) -> String {
        [
            (self.uuids, "UUIDs, timestamps and checksums"),
            (self.admin_data, "admin data"),
            (self.comments, "comments"),
            (self.reference_order, "the order of reference lists"),
        ]
        .iter()
        .filter_map(|(on, what)| on.then_some(*what))
        .collect::<Vec<_>>()
        .join("; ")
    }
}

#[derive(Default)]
struct Node {
    tag: String,
    attrs: BTreeMap<String, String>,
    content: Vec<Item>,
    preserve_space: bool,
    /// Something in it was left out.
    stripped: bool,
    /// Its UUID, also when that is left out.
    uuid: Option<String>,
    namespaces: Arc<BTreeMap<String, Arc<str>>>,
    namespace: Arc<str>,
}
enum Item {
    Element(Node),
    Text(String),
    Comment(String),
    Pi(String),
}
/// The attributes that name a state of an element rather than say something about it:
/// its UUID, checksum and timestamp.
pub(crate) const IDS: [&str; 3] = ["UUID", "S", "T"];
fn local(tag: &str) -> &str {
    tag.rsplit(':').next().unwrap_or(tag)
}
pub(crate) fn is_reference(tag: &str) -> bool {
    tag.ends_with("-REF") || tag.ends_with("-TREF") || tag.ends_with("-IREF")
}
impl Node {
    /// Drops what is ignored from a finished element.
    fn strip(&mut self, ignore: ArxmlIgnore) {
        self.uuid = self.attrs.get("UUID").cloned();
        if ignore.uuids {
            for key in IDS {
                self.attrs.remove(key);
            }
        }
        // An element left with nothing but the line breaks around what was
        // dropped is empty, as if it had never held it.
        if self.stripped
            && !self.preserve_space
            && self.content.iter().all(|c| matches!(c, Item::Text(t) if t.trim().is_empty()))
            && self.content.iter().any(|c| matches!(c, Item::Text(t) if t.contains('\n')))
        {
            self.content.clear();
        }
    }
    /// Adds a finished child element, unless it is ignored.
    fn adopt(&mut self, mut child: Node, ignore: ArxmlIgnore) {
        if ignore.admin_data && child.tag == "ADMIN-DATA" {
            self.stripped = true;
            return;
        }
        child.strip(ignore);
        self.content.push(Item::Element(child));
    }
    fn all_text(&self, out: &mut String) {
        for c in &self.content {
            match c {
                Item::Text(t) if !t.trim().is_empty() => {
                    if !out.is_empty() {
                        out.push_str(" ▸ ");
                    }
                    out.push_str(t.trim());
                }
                Item::Element(n) => n.all_text(out),
                _ => {}
            }
        }
    }
    /// What an item of a reference list points to: a reference, or an unnamed
    /// element around one (`FIBEX-ELEMENT-REF-CONDITIONAL`). Configuration values
    /// go by the definition they are for, unless that is `whole`.
    fn target(&self, whole: bool) -> Option<String> {
        let mut out = String::new();
        if is_reference(&self.tag) {
            self.all_text(&mut out);
            return (!out.is_empty()).then_some(out);
        }
        let mut definition = String::new();
        for c in &self.content {
            match c {
                Item::Element(n) if n.tag == "SHORT-NAME" => return None,
                Item::Element(n) if is_reference(&n.tag) => {
                    if n.tag == "DEFINITION-REF" {
                        n.all_text(&mut definition);
                    }
                    n.all_text(&mut out);
                }
                _ => {}
            }
        }
        let out = if whole || definition.is_empty() { out } else { definition };
        (!out.is_empty()).then_some(out)
    }
    /// The targets of a list of references: elements of one kind that each point
    /// somewhere else. Lists have a plural name (`…-REFS`, `FIBEX-ELEMENTS`); the
    /// parts of an instance reference are a path and stay in order, and so do
    /// lists that name a target twice.
    fn reference_targets(&self, whole: bool) -> Option<Vec<String>> {
        if !self.tag.ends_with('S') {
            return None;
        }
        let mut kind = None;
        let mut targets = Vec::new();
        for c in &self.content {
            match c {
                Item::Element(n) if *kind.get_or_insert(n.tag.as_str()) == n.tag => targets.push(n.target(whole)?),
                Item::Text(t) if t.trim().is_empty() => {}
                _ => return None,
            }
        }
        let unique = targets.iter().collect::<BTreeSet<_>>().len() == targets.len();
        (unique && !targets.is_empty()).then_some(targets)
    }
    fn text(&mut self, text: String) {
        if let Some(Item::Text(t)) = self.content.last_mut() {
            t.push_str(&text)
        } else {
            self.content.push(Item::Text(text))
        }
    }
    fn start(e: &BytesStart<'_>, parent: &Node) -> Result<Self, String> {
        let mut n = Self { namespaces: parent.namespaces.clone(), ..Default::default() };
        let attributes = e
            .attributes()
            .map(|a| {
                let a = a.map_err(|e| e.to_string())?;
                Ok((
                    a.key.as_ref().to_owned(),
                    quick_xml::escape::unescape(&a.value).map_err(|e| e.to_string())?.into_owned(),
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        for (key, value) in &attributes {
            if key == "xmlns" {
                Arc::make_mut(&mut n.namespaces).insert(String::new(), Arc::from(value.as_str()));
            } else if let Some(prefix) = key.strip_prefix("xmlns:") {
                Arc::make_mut(&mut n.namespaces).insert(prefix.to_owned(), Arc::from(value.as_str()));
            }
        }
        let qname = e.name();
        let name = qname.as_ref();
        let (prefix, name) = name.split_once(':').unwrap_or(("", name));
        n.namespace = n.namespaces.get(prefix).cloned().unwrap_or_default();
        if !prefix.is_empty() && n.namespace.is_empty() {
            return Err(format!("ARXML: unbound namespace prefix {prefix}"));
        }
        n.tag = name.to_owned();
        if n.namespace != parent.namespace {
            n.attrs.insert("@namespace".into(), n.namespace.to_string());
        }
        for (key, value) in attributes {
            if key == "xmlns" || key.starts_with("xmlns:") {
                continue;
            }
            let key = if let Some((prefix, name)) = key.split_once(':') {
                if prefix == "xml" {
                    key.clone()
                } else {
                    let uri =
                        n.namespaces.get(prefix).ok_or_else(|| format!("ARXML: unbound attribute prefix {prefix}"))?;
                    format!("{{{uri}}}{name}")
                }
            } else {
                key
            };
            // xsi:type holds a QName too; retaining its spelling alone could hide
            // a changed binding or report equivalent namespace aliases as different.
            let value = if key == "{http://www.w3.org/2001/XMLSchema-instance}type" {
                let (prefix, name) = value.split_once(':').unwrap_or(("", &value));
                let uri = n.namespaces.get(prefix).map(|s| s.as_ref()).unwrap_or("");
                if !prefix.is_empty() && uri.is_empty() {
                    return Err(format!("ARXML: unbound type prefix {prefix}"));
                }
                format!("{{{uri}}}{name}")
            } else {
                value
            };
            if n.attrs.insert(key.clone(), value).is_some() {
                return Err(format!("ARXML: duplicate attribute {key}"));
            }
        }
        n.preserve_space = match n.attrs.get("xml:space").map(String::as_str) {
            Some("preserve") => true,
            Some("default") => false,
            _ => parent.preserve_space,
        };
        Ok(n)
    }
    fn short_name(&self) -> Option<String> {
        let mut names = self.content.iter().filter_map(|c| match c {
            Item::Element(n) if n.tag == "SHORT-NAME" && n.namespace == self.namespace => Some(n),
            _ => None,
        });
        let n = names.next()?;
        if names.next().is_some() {
            return None;
        }
        let mut text = String::new();
        for c in &n.content {
            match c {
                Item::Text(t) => text.push_str(t),
                _ => return None,
            }
        }
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }
    fn value(mut self, ignore: ArxmlIgnore) -> Value {
        if self.attrs.is_empty() && self.content.iter().all(|c| matches!(c, Item::Text(_))) {
            return Value::String(
                self.content.into_iter().filter_map(|c| if let Item::Text(t) = c { Some(t) } else { None }).collect(),
            );
        }
        let mut out = BTreeMap::<String, Value>::new();
        if !self.attrs.is_empty() {
            out.insert(
                "@attributes".into(),
                serde_json::to_value(std::mem::take(&mut self.attrs)).expect("string attributes"),
            );
        }
        let mixed =
            self.preserve_space || self.content.iter().any(|c| matches!(c,Item::Text(t) if !t.trim().is_empty()));
        if !mixed
            && ignore.reference_order
            && let Some(targets) = self.reference_targets(false).or_else(|| self.reference_targets(true))
        {
            let mut by_target = BTreeMap::new();
            let mut kind = String::new();
            // One entry too: a list that grows from one to two must keep its form.
            let items = self.content.into_iter().filter_map(|c| if let Item::Element(n) = c { Some(n) } else { None });
            for (target, item) in targets.into_iter().zip(items) {
                kind.clone_from(&item.tag);
                by_target.insert(format!("→ {target}"), item.value(ignore));
            }
            let list = Value::Object(by_target.into_iter().collect());
            out.insert("@references".into(), element(&kind, list));
            return Value::Object(out.into_iter().collect());
        }
        let mut names = BTreeMap::<&str, BTreeSet<String>>::new();
        let mut ambiguous = BTreeSet::new();
        for c in &self.content {
            if let Item::Element(n) = c {
                match n.short_name() {
                    Some(name) if names.entry(&n.tag).or_default().insert(name.clone()) => {}
                    _ => {
                        ambiguous.insert(n.tag.clone());
                    }
                }
            }
        }
        let mut named = BTreeMap::<String, BTreeMap<String, Value>>::new();
        let mut ordered = Vec::new();
        drop(names);
        for c in self.content {
            match c {
                Item::Element(n) if !mixed && !ambiguous.contains(n.tag.as_str()) => {
                    let name = n.short_name().expect("unique name");
                    let tag = n.tag.clone();
                    named.entry(tag).or_default().insert(name, n.value(ignore));
                }
                Item::Element(n) => {
                    let tag = n.tag.clone();
                    ordered.push(element(&tag, n.value(ignore)));
                }
                Item::Text(t) if mixed => ordered.push(json!({"@text":t})),
                Item::Text(_) => {}
                Item::Comment(t) => ordered.push(json!({"@comment":t})),
                Item::Pi(t) => ordered.push(json!({"@processingInstruction":t})),
            }
        }
        if !named.is_empty() {
            out.insert(
                "@named".into(),
                Value::Object(
                    named
                        .into_iter()
                        .map(|(tag, children)| (tag.to_owned(), Value::Object(children.into_iter().collect())))
                        .collect(),
                ),
            );
        }
        if !ordered.is_empty() {
            out.insert("@content".into(), Value::Array(ordered));
        }
        Value::Object(out.into_iter().collect())
    }
}
fn element(tag: &str, value: Value) -> Value {
    Value::Object([(tag.to_owned(), value)].into_iter().collect())
}
pub fn is_arxml(text: &str) -> bool {
    let mut reader = Reader::from_str(text);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => return local(e.name().as_ref()) == "AUTOSAR",
            Ok(Event::Decl(_) | Event::Comment(_) | Event::PI(_)) => {}
            Ok(Event::Text(t)) if t.trim().is_empty() => {}
            _ => return false,
        }
    }
}
pub fn render(text: &str) -> Result<String, String> {
    render_ignoring(text, ArxmlIgnore::default())
}
/// The document around its one AUTOSAR element, without what `ignore` leaves out.
fn parse(text: &str, ignore: ArxmlIgnore) -> Result<Node, String> {
    let mut reader = Reader::from_str(text);
    let mut stack = vec![Node::default()];
    loop {
        match reader.read_event().map_err(|e| format!("ARXML: {e}"))? {
            Event::Start(e) => {
                if stack.len() >= 128 {
                    return Err("ARXML nesting exceeds 127 levels".into());
                }
                let node = Node::start(&e, stack.last().unwrap())?;
                stack.push(node);
            }
            Event::Empty(e) => {
                if stack.len() >= 128 {
                    return Err("ARXML nesting exceeds 127 levels".into());
                }
                let node = Node::start(&e, stack.last().unwrap())?;
                stack.last_mut().unwrap().adopt(node, ignore);
            }
            Event::End(_) => {
                if stack.len() <= 1 {
                    return Err("ARXML: unexpected closing element".into());
                }
                let n = stack.pop().unwrap();
                stack.last_mut().unwrap().adopt(n, ignore);
            }
            Event::Text(t) => stack.last_mut().unwrap().text(t.xml10_content().into_owned()),
            Event::CData(t) => stack.last_mut().unwrap().text(t.to_string()),
            Event::GeneralRef(r) => {
                let name = r.to_string();
                let decoded =
                    quick_xml::escape::unescape(&format!("&{name};")).map_err(|e| e.to_string())?.into_owned();
                stack.last_mut().unwrap().text(decoded);
            }
            Event::Comment(_) if ignore.comments => stack.last_mut().unwrap().stripped = true,
            Event::Comment(t) => stack.last_mut().unwrap().content.push(Item::Comment(t.to_string())),
            Event::PI(t) => stack.last_mut().unwrap().content.push(Item::Pi(t.as_ref().to_owned())),
            Event::DocType(_) => return Err("ARXML: document type declarations are unsupported".into()),
            Event::Decl(_) => {}
            Event::Eof => break,
        }
    }
    if stack.len() != 1 {
        return Err("ARXML: unclosed element".into());
    }
    let d = stack.pop().unwrap();
    let roots: Vec<_> =
        d.content.iter().filter_map(|c| if let Item::Element(n) = c { Some(n) } else { None }).collect();
    if roots.len() != 1
        || local(&roots[0].tag) != "AUTOSAR"
        || d.content.iter().any(|c| matches!(c,Item::Text(t) if !t.trim().is_empty()))
    {
        return Err("ARXML: expected one AUTOSAR root element".into());
    }
    drop(roots);
    Ok(d)
}
/// The structure without the details that `ignore` leaves out.
pub fn render_ignoring(text: &str, ignore: ArxmlIgnore) -> Result<String, String> {
    let value = document(parse(text, ignore)?, ignore);
    serde_json::to_string_pretty(&value).map(|s| s + "\n").map_err(|e| e.to_string())
}
fn document(d: Node, ignore: ArxmlIgnore) -> Value {
    let mut root = None;
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut seen_root = false;
    for item in d.content {
        let entry = match item {
            Item::Element(n) => {
                seen_root = true;
                let tag = n.tag.clone();
                root = Some(element(&tag, n.value(ignore)));
                continue;
            }
            Item::Comment(t) => json!({"@comment": t}),
            Item::Pi(t) => json!({"@processingInstruction": t}),
            Item::Text(_) => continue,
        };
        if seen_root {
            after.push(entry);
        } else {
            before.push(entry);
        }
    }
    let mut value = root.expect("validated root element");
    let object = value.as_object_mut().expect("document object");
    if !before.is_empty() {
        object.insert("@before".into(), Value::Array(before));
    }
    if !after.is_empty() {
        object.insert("@after".into(), Value::Array(after));
    }
    value
}

/// A named element of a package, or a package without its elements and subpackages.
pub(crate) struct Fragment {
    /// AUTOSAR path, `/Package/Element`.
    pub path: String,
    pub tag: String,
    /// The structure as compact JSON: equal text is equal content.
    pub json: String,
    /// For a package: it holds elements or packages.
    pub holds: bool,
    /// For a package: it says more than its name (a category, admin data, a comment).
    pub extra: bool,
    /// Also when UUIDs are ignored: they still tell which element this is.
    pub uuid: Option<String>,
    /// For an element with a variation point: its label or condition. Variants share
    /// one name, and are not definitions that contradict each other.
    pub variant: Option<String>,
}
/// One ARXML file taken apart by AUTOSAR path, to be merged with the other files of
/// a project.
pub(crate) struct Parts {
    /// What is left of the file without its packages: schema, admin data.
    pub header: String,
    /// The comments outside the packages.
    pub comments: Vec<String>,
    pub fragments: Vec<Fragment>,
}
/// The lists that hold packages, those of AUTOSAR 3 included.
const PACKAGE_LISTS: [&str; 3] = ["AR-PACKAGES", "SUB-PACKAGES", "TOP-LEVEL-PACKAGES"];
pub(crate) const PACKAGE: &str = "AR-PACKAGE";
/// The comments of a package, in alphabetical order.
pub(crate) const COMMENTS: &str = "@comments";

impl Node {
    /// Moves the children that `take` accepts out of the lists named `lists`; a list
    /// with nothing else in it goes too.
    fn take_from(&mut self, lists: &[&str], take: impl Fn(&Node) -> bool) -> Vec<Node> {
        let mut out = Vec::new();
        self.content.retain_mut(|item| {
            let Item::Element(list) = item else { return true };
            if !lists.contains(&list.tag.as_str()) {
                return true;
            }
            for item in std::mem::take(&mut list.content) {
                match item {
                    Item::Element(n) if take(&n) => out.push(n),
                    other => list.content.push(other),
                }
            }
            list.tidy();
            !list.content.is_empty() || !list.attrs.is_empty()
        });
        out
    }
    /// Drops the white space around the elements of a list or package.
    fn tidy(&mut self) {
        self.content.retain(|c| !matches!(c, Item::Text(t) if t.trim().is_empty()));
        self.preserve_space = false;
    }
    /// Moves the comments between packages and elements into `out`. Which of them
    /// comes first depends on the file it is in, not on the model.
    fn take_comments(&mut self, out: &mut BTreeSet<String>) {
        self.content.retain_mut(|item| match item {
            Item::Comment(text) => {
                out.insert(std::mem::take(text));
                false
            }
            Item::Element(list) if list.tag == "ELEMENTS" || PACKAGE_LISTS.contains(&list.tag.as_str()) => {
                list.take_comments(out);
                list.tidy();
                !list.content.is_empty() || !list.attrs.is_empty()
            }
            _ => true,
        });
    }
    /// What tells this variant of an element from others with its name.
    fn variant(&self) -> Option<String> {
        let point = self.child("VARIATION-POINT")?;
        [point.child("SHORT-LABEL"), Some(point)].into_iter().flatten().map(Node::words).find(|v| !v.is_empty())
    }
    fn child(&self, tag: &str) -> Option<&Node> {
        self.content.iter().find_map(|c| match c {
            Item::Element(n) if n.tag == tag => Some(n),
            _ => None,
        })
    }
    /// All its text, on one line.
    fn words(&self) -> String {
        let mut text = String::new();
        self.all_text(&mut text);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    /// Takes the packages out of this package (or the root) into `out`.
    fn split(&mut self, path: &str, ignore: ArxmlIgnore, out: &mut Vec<Fragment>) -> bool {
        let packages = self.take_from(&PACKAGE_LISTS, |n| n.tag == PACKAGE && n.short_name().is_some());
        let found = !packages.is_empty();
        for mut package in packages {
            let name = package.short_name().expect("only named packages are taken");
            let path = format!("{path}/{name}");
            let at = out.len();
            let mut holds = package.split(&path, ignore, out);
            for element in package.take_from(&["ELEMENTS"], |n| n.short_name().is_some()) {
                holds = true;
                let name = element.short_name().expect("only named elements are taken");
                out.push(Fragment {
                    path: format!("{path}/{name}"),
                    tag: element.tag.clone(),
                    uuid: element.uuid.clone(),
                    variant: element.variant(),
                    json: element.value(ignore).to_string(),
                    holds: false,
                    extra: true,
                });
            }
            let mut comments = BTreeSet::new();
            package.take_comments(&mut comments);
            package.tidy();
            let extra = !package.attrs.is_empty() || package.content.len() > 1 || !comments.is_empty();
            let (tag, uuid) = (package.tag.clone(), package.uuid.clone());
            let mut value = package.value(ignore);
            if let (Value::Object(all), false) = (&mut value, comments.is_empty()) {
                all.insert(COMMENTS.into(), comments.into_iter().collect());
            }
            out.insert(at, Fragment { path, tag, json: value.to_string(), holds, extra, uuid, variant: None });
        }
        self.tidy();
        found
    }
}
/// Takes a file apart into its elements, by AUTOSAR path.
pub(crate) fn parts(text: &str, ignore: ArxmlIgnore) -> Result<Parts, String> {
    let mut document_node = parse(text, ignore)?;
    let mut fragments = Vec::new();
    let mut comments = BTreeSet::new();
    for item in &mut document_node.content {
        if let Item::Element(root) = item {
            root.split("", ignore, &mut fragments);
            root.take_comments(&mut comments);
        }
    }
    document_node.take_comments(&mut comments);
    let header = document(document_node, ignore).to_string();
    Ok(Parts { header, comments: comments.into_iter().collect(), fragments })
}

/// The line on which an element starts in a file as one of its views shows it: the
/// source, or a JSON tree. `None` when it is not there.
pub fn locate(text: &str, path: &str, tag: &str) -> Option<usize> {
    let wanted: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    if text.trim_start_matches('\u{feff}').trim_start().starts_with('<') {
        locate_source(text, &wanted, tag)
    } else {
        locate_tree(text, &wanted, tag)
    }
}
fn locate_source(text: &str, wanted: &[&str], tag: &str) -> Option<usize> {
    let mut reader = Reader::from_str(text);
    // Open elements: tag, where it starts, and its name once that was read.
    let mut stack: Vec<(String, usize, Option<String>)> = Vec::new();
    loop {
        let at = reader.buffer_position() as usize;
        match reader.read_event().ok()? {
            Event::Start(e) => stack.push((local(e.name().as_ref()).to_owned(), at, None)),
            Event::End(_) => drop(stack.pop()?),
            Event::Text(t) if stack.last().is_some_and(|(tag, ..)| tag == "SHORT-NAME") => {
                let named = stack.len().checked_sub(2)?;
                stack[named].2 = Some(t.xml10_content().trim().to_owned());
                if stack[named].0 == tag
                    && stack.iter().filter_map(|(_, _, name)| name.as_deref()).eq(wanted.iter().copied())
                {
                    return Some(text[..stack[named].1].matches('\n').count());
                }
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}
fn locate_tree(text: &str, wanted: &[&str], tag: &str) -> Option<usize> {
    const NAMED: &str = "\"@named\"";
    let quoted = |name: &str| Value::from(name).to_string();
    let (wanted, tag): (Vec<_>, _) = (wanted.iter().map(|w| quoted(w)).collect(), quoted(tag));
    let (name, package) = wanted.split_last()?;
    let short_name = format!("\"SHORT-NAME\": {name}");
    let mut stack: Vec<&str> = Vec::new();
    // The configuration view names modules without their packages.
    let mut module = None;
    for (at, line) in text.lines().enumerate() {
        let line = line.trim();
        let line = line.strip_suffix(',').unwrap_or(line);
        let path = |stack: &[&str]| -> Vec<String> {
            (2..stack.len()).filter(|&i| stack[i - 2] == NAMED).map(|i| stack[i].to_owned()).collect()
        };
        if matches!(line, "}" | "]") {
            stack.pop();
        } else if let Some(key) = line.strip_suffix(['{', '[']) {
            let key = key.trim_end();
            stack.push(key.strip_suffix(':').unwrap_or(key));
            if key.strip_suffix(':') == Some(name) {
                match stack.as_slice() {
                    [.., NAMED, kind, _] if *kind == tag && path(&stack) == wanted => return Some(at),
                    [_, _] => module = module.or(Some(at)),
                    _ => {}
                }
            }
        } else if line == short_name
            // Next to an unnamed element of its kind, it is an entry of a list.
            && matches!(stack.as_slice(), [.., kind, "\"@content\"", ""] if *kind == tag)
            && path(&stack) == package
        {
            return Some(at);
        }
    }
    module
}
#[cfg(test)]
mod tests {
    use super::*;
    fn doc(s: &str) -> String {
        format!("<AUTOSAR><ELEMENTS>{s}</ELEMENTS></AUTOSAR>")
    }
    fn named(tag: &str, n: &str, v: &str) -> String {
        format!("<{tag}><SHORT-NAME>{n}</SHORT-NAME><VALUE>{v}</VALUE></{tag}>")
    }
    #[test]
    fn reordering_named_siblings_preserves_comparison() {
        let a = named("SW-COMPONENT-TYPE", "A", "1");
        let b = named("SW-COMPONENT-TYPE", "B", "2");
        assert_eq!(render(&doc(&(a.clone() + &b))).unwrap(), render(&doc(&(b + &a))).unwrap());
        assert_ne!(render(&doc(&a)).unwrap(), render(&doc(&named("SW-COMPONENT-TYPE", "A", "3"))).unwrap());
    }
    #[test]
    fn ambiguous_and_unnamed_elements_keep_order() {
        for (a, b) in [(named("X", "A", "1"), named("X", "A", "2")), ("<REF>A</REF>".into(), "<REF>B</REF>".into())] {
            assert_ne!(render(&doc(&(a.clone() + &b))).unwrap(), render(&doc(&(b + &a))).unwrap());
        }
    }
    #[test]
    fn identity_is_scoped_by_parent_and_tag() {
        let text = render(&doc(&(named("X", "Same", "1") + &named("Y", "Same", "2")))).unwrap();
        assert!(text.contains("\"X\"") && text.contains("\"Y\""));
        let a = doc(
            "<P><SHORT-NAME>P1</SHORT-NAME><X><SHORT-NAME>A</SHORT-NAME><V>1</V></X></P><P><SHORT-NAME>P2</SHORT-NAME><X><SHORT-NAME>A</SHORT-NAME><V>2</V></X></P>",
        );
        assert_ne!(render(&a).unwrap(), render(&a.replace("<V>1</V>", "<V>3</V>")).unwrap());
    }
    #[test]
    fn keeps_attributes_entities_and_mixed_content() {
        let s=render("<a:AUTOSAR xmlns:a=\"urn:autosar\"><X DEST=\"T\"> a &amp; b<![CDATA[ c ]]><Y/> end</X><!--note--></a:AUTOSAR>").unwrap();
        for t in ["urn:autosar", "DEST", "a & b", " c ", " end", "note"] {
            assert!(s.contains(t), "{s}");
        }
        assert_ne!(render(&doc("<X>one<Y/>two</X>")).unwrap(), render(&doc("<X>two<Y/>one</X>")).unwrap());
    }
    #[test]
    fn document_comments_and_processing_instructions_stay_visible() {
        let text = render("<!--before--><AUTOSAR/><?tool after?>").unwrap();
        assert!(text.contains("before") && text.contains("tool after"));
        assert_ne!(text, render("<!--changed--><AUTOSAR/><?tool after?>").unwrap());
    }
    #[test]
    fn rejects_malformed_or_excessively_deep_documents() {
        for s in
            ["<AUTOSAR>", "<AUTOSAR/><AUTOSAR/>", "<OTHER/>", "<!DOCTYPE AUTOSAR><AUTOSAR/>", "<AUTOSAR><X></AUTOSAR>"]
        {
            assert!(render(s).is_err(), "{s}");
        }
        assert!(render(&format!("<AUTOSAR>{}{}</AUTOSAR>", "<X>".repeat(130), "</X>".repeat(130))).is_err());
    }
    #[test]
    fn namespace_aliases_match_but_namespace_uris_differ() {
        let a = "<a:AUTOSAR xmlns:a='urn:autosar' xmlns:x='urn:attrs'><a:X x:DEST='T'><a:SHORT-NAME>A</a:SHORT-NAME></a:X></a:AUTOSAR>";
        let b = a.replace("a:", "b:").replace("xmlns:a", "xmlns:b").replace("x:", "y:").replace("xmlns:x", "xmlns:y");
        assert_eq!(render(a).unwrap(), render(&b).unwrap());
        assert_ne!(render(a).unwrap(), render(&a.replace("urn:autosar", "urn:other")).unwrap());
        assert!(render("<a:AUTOSAR/>").is_err());
    }

    #[test]
    fn xml_space_preserve_is_inherited_and_can_be_reset() {
        let a = "<AUTOSAR><X xml:space='preserve'> <Y/> </X></AUTOSAR>";
        assert_ne!(render(a).unwrap(), render(&a.replace("> <Y/>", "><Y/>")).unwrap());
        let a = "<AUTOSAR xml:space='preserve'><X> <Y/> </X></AUTOSAR>";
        assert_ne!(render(a).unwrap(), render(&a.replace("> <Y/>", "><Y/>")).unwrap());
        let a = "<AUTOSAR xml:space='preserve'><X xml:space='default'> <Y/> </X></AUTOSAR>";
        assert_eq!(render(a).unwrap(), render(&a.replace("> <Y/>", "><Y/>")).unwrap());
    }
    #[test]
    fn type_qnames_retain_namespace_semantics() {
        let a = "<AUTOSAR xmlns:xsi='http://www.w3.org/2001/XMLSchema-instance' xmlns:t='urn:types'><X xsi:type='t:Thing'/></AUTOSAR>";
        assert_eq!(render(a).unwrap(), render(&a.replace("xmlns:t", "xmlns:u").replace("t:Thing", "u:Thing")).unwrap());
        assert_ne!(render(a).unwrap(), render(&a.replace("urn:types", "urn:other")).unwrap());
        assert!(render("<AUTOSAR xmlns:a='urn:a' xmlns:b='urn:a' a:x='1' b:x='2'/>").is_err());
    }

    fn ignoring(set: impl Fn(&mut ArxmlIgnore)) -> ArxmlIgnore {
        let mut ignore = ArxmlIgnore::default();
        set(&mut ignore);
        ignore
    }
    #[test]
    fn each_filter_hides_its_own_detail_and_nothing_else() {
        let plain = "<AUTOSAR>\n<X>\n<SHORT-NAME>A</SHORT-NAME>\n<VALUE>1</VALUE>\n</X>\n</AUTOSAR>";
        let changed_value = plain.replace("<VALUE>1", "<VALUE>2");
        let cases = [
            (
                ignoring(|i| i.uuids = true),
                plain.replace("<X>", "<X UUID=\"u1\" S=\"abc\" T=\"2026-12-23T10:00:00Z\">"),
            ),
            (
                ignoring(|i| i.admin_data = true),
                plain.replace("<VALUE>", "<ADMIN-DATA><SDGS><SDG GID=\"tool\"/></SDGS></ADMIN-DATA>\n<VALUE>"),
            ),
            (ignoring(|i| i.comments = true), plain.replace("<VALUE>1", "<!-- exported by tool --><VALUE>1<!--one-->")),
        ];
        for (n, (ignore, noisy)) in cases.iter().enumerate() {
            assert_ne!(render(plain).unwrap(), render(noisy).unwrap());
            assert_eq!(render_ignoring(plain, *ignore).unwrap(), render_ignoring(noisy, *ignore).unwrap());
            assert_ne!(render_ignoring(&changed_value, *ignore).unwrap(), render_ignoring(noisy, *ignore).unwrap());
            for (_, other) in cases.iter().enumerate().filter(|(m, _)| *m != n).map(|(_, c)| c) {
                assert_ne!(render_ignoring(plain, *ignore).unwrap(), render_ignoring(other, *ignore).unwrap());
            }
        }
        // Without admin data an element that held nothing else is as empty as one that never had any.
        let empty = "<AUTOSAR><Y></Y></AUTOSAR>";
        let admin = "<AUTOSAR><Y>\n  <ADMIN-DATA/>\n</Y></AUTOSAR>";
        let ignore = ignoring(|i| i.admin_data = true);
        assert_eq!(render_ignoring(empty, ignore).unwrap(), render_ignoring(admin, ignore).unwrap());
        // A value of white space only is left alone where nothing was left out of it.
        let (blank, none) = ("<AUTOSAR><VALUE>\n</VALUE></AUTOSAR>", "<AUTOSAR><VALUE/></AUTOSAR>");
        let all = ArxmlIgnore { uuids: true, admin_data: true, comments: true, reference_order: true };
        for ignore in cases.iter().map(|(ignore, _)| *ignore).chain([all]) {
            assert_ne!(render_ignoring(blank, ignore).unwrap(), render_ignoring(none, ignore).unwrap(), "{ignore:?}");
        }
        // Other attributes stay.
        let ignore = ignoring(|i| i.uuids = true);
        assert!(render_ignoring("<AUTOSAR><Y DEST=\"T\" UUID=\"u\"/></AUTOSAR>", ignore).unwrap().contains("DEST"));
    }
    #[test]
    fn reference_lists_match_by_target() {
        let ignore = ignoring(|i| i.reference_order = true);
        let same = |a: &str, b: &str| render_ignoring(a, ignore).unwrap() == render_ignoring(b, ignore).unwrap();
        let list = |items: &[&str]| {
            let items: String = items
                .iter()
                .map(|t| format!("<FIBEX-ELEMENT-REF-CONDITIONAL><FIBEX-ELEMENT-REF DEST=\"I-PDU\">{t}</FIBEX-ELEMENT-REF></FIBEX-ELEMENT-REF-CONDITIONAL>"))
                .collect();
            format!("<AUTOSAR><FIBEX-ELEMENTS>{items}</FIBEX-ELEMENTS></AUTOSAR>")
        };
        assert_ne!(render(&list(&["/P/A", "/P/B"])).unwrap(), render(&list(&["/P/B", "/P/A"])).unwrap());
        assert!(same(&list(&["/P/A", "/P/B"]), &list(&["/P/B", "/P/A"])));
        assert!(!same(&list(&["/P/A", "/P/B"]), &list(&["/P/A", "/P/C"])));
        assert!(!same(&list(&["/P/A", "/P/B"]), &list(&["/P/A"])));
        // Naming a target twice is content; the list keeps its order.
        assert!(!same(&list(&["/P/A", "/P/A", "/P/B"]), &list(&["/P/A", "/P/B"])));
        // Plain references, with what they carry.
        let refs = |x: &str| format!("<AUTOSAR><PORT-REFS>{x}</PORT-REFS></AUTOSAR>");
        let (a, b) = ("<PORT-REF DEST=\"P\">/A</PORT-REF>", "<PORT-REF DEST=\"P\">/B</PORT-REF>");
        assert!(same(&refs(&format!("{a}{b}")), &refs(&format!("{b}{a}"))));
        assert!(!same(&refs(&format!("{a}{b}")), &refs(&format!("{b}{}", a.replace("\"P\"", "\"R\"")))));
        // The path of an instance reference is not a list, nor are other values.
        for tag in ["TARGET-IREF", "VALUES"] {
            let doc = |x: &str, y: &str| {
                let item = if tag == "VALUES" { "V" } else { "CONTEXT-REF" };
                format!("<AUTOSAR><{tag}><{item}>{x}</{item}><{item}>{y}</{item}></{tag}></AUTOSAR>")
            };
            assert!(!same(&doc("/A", "/B"), &doc("/B", "/A")), "{tag}");
        }
        // Configuration values go by definition, so a changed one keeps its place.
        let value = |def: &str, v: &str| {
            format!(
                "<ECUC-REFERENCE-VALUE><DEFINITION-REF>{def}</DEFINITION-REF><VALUE-REF>{v}</VALUE-REF></ECUC-REFERENCE-VALUE>"
            )
        };
        let values = |x: String| format!("<AUTOSAR><REFERENCE-VALUES>{x}</REFERENCE-VALUES></AUTOSAR>");
        let text = render_ignoring(&values(value("/D/A", "/X") + &value("/D/B", "/Y")), ignore).unwrap();
        assert!(text.contains("\"→ /D/A\": {"), "{text}");
        // Several values of one definition go by definition and value.
        let (x, y) = (value("/D/A", "/X"), value("/D/A", "/Y"));
        assert!(same(&values(format!("{x}{y}")), &values(format!("{y}{x}"))));
    }
    #[test]
    fn elements_are_located_in_every_view() {
        let signal = |n: &str| format!("<I-SIGNAL><SHORT-NAME>{n}</SHORT-NAME>\n<LENGTH>1</LENGTH></I-SIGNAL>\n");
        let package = |n: &str, inner: &str| {
            format!("<AR-PACKAGE><SHORT-NAME>{n}</SHORT-NAME><ELEMENTS>\n{inner}</ELEMENTS></AR-PACKAGE>\n")
        };
        let other = "<PDU><SHORT-NAME>A</SHORT-NAME></PDU>\n";
        let text = format!(
            "<?xml version=\"1.0\"?>\n<AUTOSAR><AR-PACKAGES>\n{}{}</AR-PACKAGES></AUTOSAR>",
            package("P", &(other.to_owned() + &signal("A"))),
            package("Q", &(signal("B") + &signal("A")))
        );
        let at = |text: &str, path: &str, tag: &str| {
            locate(text, path, tag).map(|n| text.lines().nth(n).unwrap().trim().to_owned())
        };
        assert_eq!(locate(&text, "/P/A", "PDU"), Some(3));
        assert_eq!(locate(&text, "/P/A", "I-SIGNAL"), Some(4));
        assert_eq!(locate(&text, "/Q/A", "I-SIGNAL"), Some(10));
        assert_eq!(locate(&text, "/Q", "AR-PACKAGE"), Some(7));
        assert_eq!((locate(&text, "/Q/C", "I-SIGNAL"), locate(&text, "", "AUTOSAR")), (None, None));
        let tree = render(&text).unwrap();
        assert_eq!(at(&tree, "/Q/A", "I-SIGNAL").as_deref(), Some("\"A\": {"));
        let (p, q) = (locate(&tree, "/P/A", "I-SIGNAL"), locate(&tree, "/Q/A", "I-SIGNAL"));
        assert!(p < locate(&tree, "/Q", "AR-PACKAGE") && locate(&tree, "/Q", "AR-PACKAGE") < q);
        assert_eq!(locate(&tree, "/Q/C", "I-SIGNAL"), None);
        // With an unnamed sibling, elements are a list, and only the name is left.
        let tree = render(&text.replace("<I-SIGNAL><SHORT-NAME>B</SHORT-NAME>", "<I-SIGNAL>")).unwrap();
        assert_eq!(at(&tree, "/Q/A", "I-SIGNAL").as_deref(), Some("\"SHORT-NAME\": \"A\""));
        assert!(locate(&tree, "/Q/A", "I-SIGNAL") > locate(&tree, "/Q", "AR-PACKAGE"));
        // The configuration view goes by names alone.
        assert_eq!(
            locate("{\n  \"Com\": {\n    \"@def\": \"x\"\n  }\n}\n", "/Cfg/Com", "ECUC-MODULE-CONFIGURATION-VALUES"),
            Some(1)
        );
        assert_eq!(locate("<AUTOSAR><broken", "/P/A", "I-SIGNAL"), None);
    }
}
