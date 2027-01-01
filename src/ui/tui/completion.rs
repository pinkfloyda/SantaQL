use std::collections::BTreeMap;

use santaql::{
    compile,
    plan::{Catalog, Field, Kind, Schema, Type, display_name},
};

const STAGES: &[&str] = &[
    "filter",
    "expand",
    "join",
    "left join",
    "group by",
    "stats",
    "order by",
    "limit",
    "distinct",
];

// Each entry ends at the parenthesis so that its argument comes next.
const FUNCTIONS: &[(&str, &str)] = &[
    ("boolean(", "Boolean"),
    ("collect(", "List"),
    ("date(", "Date"),
    ("decimal(", "Decimal"),
    ("flatten(", "List"),
    ("float(", "Float"),
    ("length(", "Integer"),
    ("timestamp(", "Timestamp"),
    ("timestamp_ns(", "Timestamp(ns)"),
    ("timestamp_tz(", "TimestampTZ"),
    ("year(", "Integer"),
];

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Suggestion {
    pub value: String,
    pub detail: String,
}

pub(super) struct Completion {
    pub items: Vec<Suggestion>,
    pub replace_chars: usize,
    pub selected: usize,
}

impl Completion {
    pub fn suggest(draft: &str, catalog: &Catalog) -> Option<Self> {
        let mut tokens = scan(draft)?;
        let partial = if tokens.last().is_some_and(|token| {
            token.end == draft.len() && matches!(token.kind, TokenKind::Word(_, false))
        }) {
            let token = tokens.pop()?;
            &draft[token.start..]
        } else {
            ""
        };
        let last = tokens.last();
        if last.is_some_and(|token| matches!(token.kind, TokenKind::Literal | TokenKind::Index)) {
            return None;
        }
        let frames = open_frames(&tokens);
        let in_query = collect_start(&tokens, &frames, catalog);
        let start = in_query.unwrap_or(0);
        let current = &tokens[start..];
        let in_projection = frames.last().is_some_and(|&open| tokens[open].is('{'));
        // This includes the brackets and calls nested in a projection.
        let within_projection = frames
            .iter()
            .any(|&open| open >= start && tokens[open].is('{'));

        let mut items = if last.is_some_and(|token| token.is('|')) {
            STAGES
                .iter()
                .map(|stage| suggestion(*stage, "stage"))
                .collect()
        } else if current.is_empty()
            || last.is_some_and(|token| token.keyword("join"))
            || after_relation_binding(&tokens, draft, catalog)
        {
            relations(&tokens, draft, catalog)
        } else if last.is_some_and(|token| token.is('.')) {
            let scope = scope(draft, &tokens, &frames, start, catalog);
            let receiver = receiver_before(draft, &tokens[..tokens.len() - 1])?;
            fields(object_fields(&scope.resolve(receiver)?.kind)?)
        } else if last.is_some_and(|token| token.is('('))
            && let Some(function) = tokens.iter().rev().nth(1).and_then(Token::name)
            && matches!(function, "sum" | "avg" | "min" | "max" | "count")
        {
            let scope = scope(draft, &tokens, &frames, start, catalog);
            if !scope.stats {
                return None;
            }
            scope
                .fields
                .iter()
                .filter(|field| match function {
                    "sum" | "avg" => field.ty.numeric(),
                    "min" | "max" => field.ty.ordered_scalar(),
                    _ => true,
                })
                .map(|field| suggestion(display_name(&field.name), format!("{:#}", field.ty)))
                .collect()
        } else if (within_projection || is_field_stage(current)) && expects_operand(current) {
            let scope = scope(draft, &tokens, &frames, start, catalog);
            if scope.stats && last.is_some_and(|token| token.is(':')) {
                statistics(&scope.fields, &scope.aliases)
            } else {
                let mut items = fields(&scope.fields);
                items.extend(
                    scope
                        .aliases
                        .keys()
                        .map(|name| suggestion(display_name(name), "alias")),
                );
                // A brace or comma in a projection is followed by a field name.
                let names_field =
                    in_projection && last.is_some_and(|token| token.is('{') || token.is(','));
                if !names_field {
                    items.extend(FUNCTIONS.iter().map(|(name, ty)| suggestion(*name, *ty)));
                }
                items
            }
        } else {
            return None;
        };

        let partial_lower = partial.to_lowercase();
        items.retain(|item| {
            item.value
                .trim_start_matches('`')
                .to_lowercase()
                .starts_with(&partial_lower)
        });
        (!items.is_empty()).then_some(Self {
            items,
            replace_chars: partial.chars().count(),
            selected: 0,
        })
    }

    pub fn step(&mut self, forward: bool) {
        let len = self.items.len();
        let step = if forward { 1 } else { len - 1 };
        self.selected = (self.selected + step) % len;
    }
}

// The editor only needs token boundaries and unfinished scopes. Complete
// prefixes are bound by the normal compiler below.
struct Token {
    kind: TokenKind,
    start: usize,
    end: usize,
}

enum TokenKind {
    Word(String, bool),
    Symbol(char),
    Index,
    Literal,
}

impl Token {
    fn is(&self, symbol: char) -> bool {
        matches!(self.kind, TokenKind::Symbol(ch) if ch == symbol)
    }

    fn name(&self) -> Option<&str> {
        match &self.kind {
            TokenKind::Word(name, _) => Some(name),
            _ => None,
        }
    }

    fn keyword(&self, word: &str) -> bool {
        matches!(&self.kind, TokenKind::Word(name, false) if name == word)
    }
}

fn scan(input: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut chars = input.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        let kind = match ch {
            ch if ch.is_whitespace() => continue,
            '#' => {
                while chars.next_if(|&(_, ch)| ch != '\n').is_some() {}
                // No suggestions while the cursor is inside the comment.
                chars.peek()?;
                continue;
            }
            ch @ ('\'' | '"' | '`') => {
                let mut word = String::new();
                loop {
                    match chars.next()?.1 {
                        end if end == ch => break,
                        '\\' => word.push(chars.next()?.1),
                        '\n' | '\r' => return None,
                        next => word.push(next),
                    }
                }
                if ch == '`' {
                    TokenKind::Word(word, true)
                } else {
                    TokenKind::Literal
                }
            }
            ch if ch.is_alphabetic() || ch == '_' => {
                while chars
                    .next_if(|&(_, ch)| ch.is_alphanumeric() || ch == '_')
                    .is_some()
                {}
                let end = chars.peek().map_or(input.len(), |&(end, _)| end);
                TokenKind::Word(input[start..end].into(), false)
            }
            '0'..='9' => {
                while chars.next_if(|&(_, ch)| ch.is_ascii_digit()).is_some() {}
                if chars.next_if(|&(_, ch)| ch == '.').is_some() {
                    while chars.next_if(|&(_, ch)| ch.is_ascii_digit()).is_some() {}
                    TokenKind::Literal
                } else {
                    TokenKind::Index
                }
            }
            '.' if input[start..].starts_with("...") => {
                chars.next();
                chars.next();
                TokenKind::Literal
            }
            ch => TokenKind::Symbol(ch),
        };
        let end = chars.peek().map_or(input.len(), |&(end, _)| end);
        tokens.push(Token { kind, start, end });
    }
    Some(tokens)
}

fn open_frames(tokens: &[Token]) -> Vec<usize> {
    let mut open = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.is('{') || token.is('(') || token.is('[') {
            open.push(index);
        } else if let Some(&last) = open.last()
            && ((token.is('}') && tokens[last].is('{'))
                || (token.is(')') && tokens[last].is('('))
                || (token.is(']') && tokens[last].is('[')))
        {
            open.pop();
        }
    }
    open
}

fn top_pipe(tokens: &[Token]) -> Option<usize> {
    let mut depth: usize = 0;
    let mut pipe = None;
    for (index, token) in tokens.iter().enumerate() {
        if token.is('|') && depth == 0 {
            pipe = Some(index);
        } else if token.is('{') || token.is('(') || token.is('[') {
            depth += 1;
        } else if token.is('}') || token.is(')') || token.is(']') {
            depth = depth.saturating_sub(1);
        }
    }
    pipe
}

fn is_field_stage(tokens: &[Token]) -> bool {
    top_pipe(tokens).is_some_and(|pipe| {
        let stage = &tokens[pipe + 1..];
        stage.first().is_some_and(|token| {
            ["filter", "order", "group", "expand"]
                .iter()
                .any(|word| token.keyword(word))
        }) && !stage.iter().any(|token| token.is('}'))
    })
}

/// Whether a field or value can come next. After a complete value only an
/// operator, a separator, or another stage can follow.
fn expects_operand(tokens: &[Token]) -> bool {
    let Some((last, before)) = tokens.split_last() else {
        return false;
    };
    match &last.kind {
        TokenKind::Symbol('}' | ')' | ']') => false,
        // An opening bracket after a value starts an index or an alias.
        TokenKind::Symbol('[') => expects_operand(before),
        TokenKind::Symbol(_) => true,
        TokenKind::Word(word, false) => match word.as_str() {
            "and" | "or" | "not" => true,
            "filter" | "expand" => before.last().is_some_and(|token| token.is('|')),
            "by" => before
                .last()
                .is_some_and(|token| token.keyword("order") || token.keyword("group")),
            _ => false,
        },
        _ => false,
    }
}

fn after_relation_binding(tokens: &[Token], draft: &str, catalog: &Catalog) -> bool {
    let [.., as_word, name] = tokens else {
        return false;
    };
    as_word.keyword("as")
        && name.name().is_some()
        && compile(
            &format!("{} {}", &draft[..name.end], &draft[name.start..name.end]),
            catalog,
        )
        .is_ok()
}

fn relations(tokens: &[Token], draft: &str, catalog: &Catalog) -> Vec<Suggestion> {
    let mut items: Vec<_> = catalog
        .keys()
        .map(|name| suggestion(display_name(name), "Bag"))
        .collect();
    for (index, pair) in tokens.windows(2).enumerate() {
        if pair[0].keyword("as")
            && let Some(name) = pair[1].name()
            && !catalog.contains_key(name)
            && compile(
                &format!("{} {}", &draft[..pair[1].end], display_name(name)),
                catalog,
            )
            .is_ok()
            && !items.iter().any(|item| item.value == display_name(name))
            && open_frames(&tokens[..index]).is_empty()
        {
            items.push(suggestion(display_name(name), "named Bag"));
        }
    }
    items
}

#[derive(Default)]
struct Scope {
    fields: Schema,
    aliases: BTreeMap<String, Type>,
    stats: bool,
}

impl Scope {
    fn resolve(&self, receiver: &str) -> Option<Type> {
        let mut fields = self.fields.clone();
        for (name, ty) in &self.aliases {
            if fields.iter().any(|field| &field.name == name) {
                continue;
            }
            fields.push(Field::new(name, ty.clone()));
        }
        let catalog = Catalog::from([("CompletionInput".into(), fields)]);
        compile(
            &format!("CompletionInput {{ value: {receiver} }}"),
            &catalog,
        )
        .ok()?
        .schema
        .pop()
        .map(|field| field.ty)
    }
}

fn collect_start(tokens: &[Token], frames: &[usize], catalog: &Catalog) -> Option<usize> {
    frames.iter().rev().find_map(|&open| {
        (tokens[open].is('(')
            && open > 0
            && tokens[open - 1].keyword("collect")
            && tokens
                .get(open + 1)
                .is_none_or(|token| token.name().is_some_and(|name| catalog.contains_key(name))))
        .then_some(open + 1)
    })
}

fn scope(
    draft: &str,
    tokens: &[Token],
    frames: &[usize],
    start: usize,
    catalog: &Catalog,
) -> Scope {
    let mut braces = frames
        .iter()
        .copied()
        .filter(|&i| i >= start && tokens[i].is('{'));
    let first_brace = braces.next();
    let end = first_brace.unwrap_or(tokens.len());
    let header = &tokens[start..end];
    let stage = top_pipe(header);
    let aggregation = first_brace.is_some()
        && stage
            .and_then(|pipe| header.get(pipe + 1))
            .is_some_and(|token| {
                (token.keyword("stats") || token.keyword("group"))
                    && !header[stage.unwrap_or_default()..]
                        .iter()
                        .any(|token| token.is('}'))
            });
    let source_offset = tokens.get(start).map_or(draft.len(), |token| token.start);
    let prefix = &draft[source_offset..header.last().map_or(source_offset, |token| token.end)];
    let before_stage = stage.map(|stage| &draft[source_offset..header[stage].start]);

    let bind = |query: &str| compile(query, catalog);
    let mut probe = prefix.to_owned();
    let fields = if aggregation {
        probe = before_stage.unwrap_or(prefix).to_owned();
        bind(&probe)
    } else {
        bind(prefix).or_else(|_| {
            if let Some(on) = header.iter().rev().find(|token| token.keyword("on")) {
                probe = format!("{} true", &draft[source_offset..on.end]);
                if let Ok(plan) = bind(&probe) {
                    return Ok(plan);
                }
            }
            probe = before_stage.unwrap_or(prefix).to_owned();
            bind(&probe)
        })
    };
    let mut scope = Scope {
        fields: fields.map(|plan| plan.schema).unwrap_or_default(),
        stats: aggregation,
        ..Scope::default()
    };
    if start >= 2 {
        let parent = &tokens[..start - 2];
        let parent_frames = open_frames(parent);
        let parent_start = collect_start(parent, &parent_frames, catalog).unwrap_or(0);
        scope.aliases = self::scope(draft, parent, &parent_frames, parent_start, catalog).aliases;
    }
    for alias in header.windows(3).filter_map(list_alias) {
        if let Ok(plan) = bind(&format!(
            "{probe} {{ completionAlias: {} }}",
            display_name(alias)
        )) && let Some(field) = plan.schema.into_iter().next()
            && !scope.fields.iter().any(|field| field.name == alias)
        {
            scope.aliases.insert(alias.into(), field.ty);
        }
    }
    for index in braces {
        scope.stats = false;
        let mut receiver = &tokens[..index];
        let mut alias = None;
        if receiver.len() >= 3
            && let Some(name) = list_alias(&receiver[receiver.len() - 3..])
        {
            alias = Some((name, true));
            receiver = &receiver[..receiver.len() - 3];
            if receiver.last().is_some_and(|token| token.keyword("as")) {
                receiver = &receiver[..receiver.len() - 1];
            }
        } else if let [head @ .., last] = receiver
            && let Some(name) = last.name()
            && let Some(previous) = head.last()
            && (previous.name().is_some() || previous.is(']'))
        {
            alias = Some((name, false));
            receiver = if previous.keyword("as") {
                &head[..head.len() - 1]
            } else {
                head
            };
        }
        let Some(receiver) = receiver_before(draft, receiver) else {
            if !receiver.last().is_some_and(|token| token.is(':')) {
                scope.fields.clear();
            }
            continue;
        };
        let Some(ty) = scope.resolve(receiver) else {
            scope.fields.clear();
            continue;
        };
        let is_list = matches!(ty.kind, Kind::List(_));
        if alias.is_some_and(|(_, element)| element != is_list) {
            scope.fields.clear();
            continue;
        }
        let item = match ty.kind {
            Kind::List(element) => *element,
            _ => ty,
        };
        scope.fields = match &item.kind {
            Kind::Object(fields) => fields.clone(),
            _ => Vec::new(),
        };
        if let Some((name, _)) = alias {
            scope.aliases.insert(name.into(), item);
        }
    }
    scope
}

fn list_alias(tokens: &[Token]) -> Option<&str> {
    let [open, name, close] = tokens else {
        return None;
    };
    (open.is('[') && close.is(']'))
        .then(|| name.name())
        .flatten()
}

fn receiver_before<'a>(draft: &'a str, tokens: &[Token]) -> Option<&'a str> {
    let end = tokens.last()?.end;
    let mut prior = tokens;
    loop {
        while let [head @ .., open, index, close] = prior {
            if open.is('[') && matches!(index.kind, TokenKind::Index) && close.is(']') {
                prior = head;
            } else {
                break;
            }
        }
        let [head @ .., last] = prior else {
            return None;
        };
        last.name()?;
        if let [rest @ .., dot] = head
            && dot.is('.')
        {
            prior = rest;
        } else {
            return Some(&draft[last.start..end]);
        }
    }
}

fn object_fields(kind: &Kind) -> Option<&Schema> {
    match kind {
        Kind::Object(fields) => Some(fields),
        Kind::List(element) => object_fields(&element.kind),
        _ => None,
    }
}

fn suggestion(value: impl Into<String>, detail: impl Into<String>) -> Suggestion {
    Suggestion {
        value: value.into(),
        detail: detail.into(),
    }
}

fn fields(fields: &[Field]) -> Vec<Suggestion> {
    fields
        .iter()
        .map(|field| suggestion(display_name(&field.name), format!("{:#}", field.ty)))
        .collect()
}

fn statistics(fields: &[Field], aliases: &BTreeMap<String, Type>) -> Vec<Suggestion> {
    let mut options = vec![suggestion("count()", "Integer")];
    let fields = fields
        .iter()
        .map(|field| (display_name(&field.name).into_owned(), &field.ty));
    let alias_fields = aliases.iter().flat_map(|(alias, ty)| {
        let fields = match &ty.kind {
            Kind::Object(fields) => fields.as_slice(),
            _ => &[],
        };
        fields.iter().map(move |field| {
            (
                format!("{}.{}", display_name(alias), display_name(&field.name)),
                &field.ty,
            )
        })
    });
    for (path, ty) in fields.chain(alias_fields) {
        if ty.numeric() {
            options.push(suggestion(
                format!("sum({path})"),
                format!("{:#}", ty.sum_result()),
            ));
            let average = if ty.kind == Kind::Float {
                "Float"
            } else {
                "Decimal"
            };
            options.push(suggestion(format!("avg({path})"), average));
        }
        if ty.ordered_scalar() {
            for function in ["min", "max"] {
                options.push(suggestion(format!("{function}({path})"), format!("{ty:#}")));
            }
        }
        options.push(suggestion(format!("count({path})"), "Integer"));
        options.push(suggestion(
            format!("collect({path})"),
            format!("List<{ty:#}>"),
        ));
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        let integer = Type::new(Kind::Integer, true);
        let string = Type::new(Kind::String, true);
        let room = Type::object(
            vec![
                Field::new("kind", string.clone()),
                Field::new("nightly", integer.clone()),
            ],
            true,
        );
        [
            (
                "Booking".into(),
                vec![
                    Field::new("hotelId", string.clone()),
                    Field::new("kind", string.clone()),
                    Field::new("nights", integer),
                ],
            ),
            (
                "Hotel".into(),
                vec![
                    Field::new("id", string.clone()),
                    Field::new("name", string.clone()),
                    Field::new(
                        "address",
                        Type::object(vec![Field::new("city", string.clone())], true),
                    ),
                    Field::new("rooms", Type::list(room, true)),
                ],
            ),
            ("Hotel archive".into(), vec![Field::new("name", string)]),
        ]
        .into_iter()
        .collect()
    }

    fn options(draft: &str) -> Vec<String> {
        Completion::suggest(draft, &catalog()).map_or_else(Vec::new, |menu| {
            menu.items.into_iter().map(|item| item.value).collect()
        })
    }

    #[test]
    fn completes_names_and_language_stages_across_lines() {
        assert_eq!(options("Hot"), ["Hotel", "`Hotel archive`"]);
        assert!(options("Booking\n|\n gro").contains(&"group by".into()));
        assert_eq!(
            options("Booking [b] | left join Hot"),
            ["Hotel", "`Hotel archive`"]
        );
        assert!(options("Hotel { name } as Names\nNa").contains(&"Names".into()));
    }

    #[test]
    fn projection_completion_uses_the_current_row_and_aliases() {
        assert_eq!(options("Hotel { rooms."), ["kind", "nightly"]);
        assert_eq!(options("Hotel { rooms[0]."), ["kind", "nightly"]);
        assert_eq!(options("Hotel { rooms[0] {"), ["kind", "nightly"]);
        assert_eq!(options("Hotel { address a { a."), ["city"]);
        assert_eq!(options("Hotel { address as a { a."), ["city"]);
        assert_eq!(options("Hotel [h] { rooms [r] { r."), ["kind", "nightly"]);
        assert_eq!(options("Hotel [h] { rooms as [r] { h.na"), ["name"]);
        assert_eq!(options("Hotel { name } {"), ["name"]);
        assert_eq!(
            options("Hotel | expand rooms as r { r."),
            ["kind", "nightly"]
        );
        assert_eq!(
            options("Booking [b] | join Hotel [h] on b.hotelId == h."),
            ["id", "name", "address", "rooms"]
        );
        assert_eq!(
            options("Booking [b] | join Hotel [h] on b.hotelId == h.id { h."),
            ["id", "name", "address", "rooms"]
        );
        assert!(options("Hotel { archive: collect(Hotel {").contains(&"rooms".into()));
    }

    #[test]
    fn a_complete_value_closes_the_field_list() {
        for draft in [
            "Hotel | order by id ",
            "Hotel | order by id d",
            "Hotel | filter name ",
            "Hotel | filter `name` ",
            "Hotel | filter length(name) ",
            "Hotel | order ",
            "Hotel | expand rooms as ",
            "Hotel { name ",
            "Hotel { name: id ",
            "Hotel { rooms [",
        ] {
            assert!(options(draft).is_empty(), "{draft}");
        }
        for draft in [
            "Hotel | order by ",
            "Hotel | order by id, ",
            "Hotel | filter ",
            "Hotel | filter not ",
            "Hotel | filter name == ",
            "Hotel | filter name == 'a' and ",
            "Hotel | expand ",
            "Hotel { name, ",
            "Hotel { x: [",
        ] {
            assert!(options(draft).contains(&"id".into()), "{draft}");
        }
    }

    #[test]
    fn value_functions_are_suggested_where_a_value_can_start() {
        assert_eq!(options("Hotel { x: len"), ["length("]);
        assert_eq!(options("Hotel { x: dat"), ["date("]);
        assert_eq!(options("Hotel | filter len"), ["length("]);
        assert_eq!(options("Hotel { x: year(da"), ["date("]);
        assert!(options("Hotel { len").is_empty());
        assert!(options("Hotel { name, len").is_empty());
        assert!(options("Hotel { x: name len").is_empty());
        for (name, _) in FUNCTIONS {
            let message = compile(&format!("Hotel {{ x: {name}) }}"), &catalog())
                .unwrap_err()
                .to_string();
            assert!(!message.contains("unknown value function"), "{message}");
        }
    }

    #[test]
    fn statistics_and_quotes_follow_the_cursor_context() {
        let calls = options("Booking | group by kind { total:");
        assert!(calls.contains(&"sum(nights)".into()));
        assert!(!calls.contains(&"sum(kind)".into()));
        assert!(calls.contains(&"collect(kind)".into()));
        assert_eq!(options("Booking | stats { total: su"), ["sum(nights)"]);
        assert_eq!(
            options("Booking | group by kind { total: sum(nights) } {"),
            ["kind", "total"]
        );
        assert!(options("Hotel { name: 'rooms.").is_empty());
        assert!(options("Hotel { n: 1.").is_empty());
        assert_eq!(options("`Hotel archive` {"), ["name"]);
    }

    #[test]
    fn comments_do_not_affect_suggestions() {
        let plain = Completion::suggest("Order | fil", &catalog()).unwrap();
        let commented = Completion::suggest("# it's { open\nOrder | fil", &catalog()).unwrap();
        assert_eq!(plain.items, commented.items);
        assert!(Completion::suggest("Order | # fil", &catalog()).is_none());
    }

    #[test]
    fn collect_outer_alias_and_aggregate_argument_are_suggested() {
        assert!(
            options("Hotel [h] { archive: collect(Booking | filter hotelId == h.")
                .contains(&"id".into())
        );
        assert_eq!(options("Booking | stats { total: sum(ni"), ["nights"]);
        assert!(!options("Booking | stats { total: sum(").contains(&"kind".into()));
    }
}
