use crate::{
    Error, Result, error,
    plan::{Binary, JoinKind, Literal, Unary},
};

#[derive(Clone, Debug)]
pub(crate) struct Document {
    pub bindings: Vec<(String, Query)>,
    pub result: Query,
}

#[derive(Clone, Debug)]
pub(crate) struct Query {
    pub source: String,
    pub alias: Option<String>,
    pub stages: Vec<Stage>,
}

#[derive(Clone, Debug)]
pub(crate) enum Stage {
    Filter(Value),
    Project(Vec<Field>),
    Join {
        kind: JoinKind,
        source: String,
        alias: String,
        on: Value,
    },
    Expand {
        list: Value,
        name: String,
    },
    Aggregate {
        keys: Vec<Field>,
        values: Vec<Field>,
    },
    Distinct,
    Order {
        keys: Vec<(Value, bool)>,
        limit: Option<u64>,
    },
    Limit(u64),
}

#[derive(Clone, Debug)]
pub(crate) enum Field {
    Named(String, Value),
    Direct(String, Option<(Option<Alias>, Vec<Field>)>),
    Spread(Value),
}

#[derive(Clone, Debug)]
pub(crate) struct Alias {
    pub name: String,
    pub element: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum Value {
    Literal(Literal),
    Name(String),
    Dot(Box<Value>, String),
    Index(Box<Value>, u64),
    Collect(Box<Query>),
    Unary(Unary, Box<Value>),
    Binary(Binary, Box<Value>, Box<Value>),
    Project(Box<Value>, Option<Alias>, Vec<Field>),
    Call(String, Vec<Value>),
    List(Vec<Value>),
    Object(Vec<Field>),
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Name(String, bool),
    Text(String),
    Number(String, bool),
    Symbol(&'static str),
    End,
}

#[derive(Clone, Debug)]
struct Spanned {
    token: Token,
    offset: usize,
}

/// Lines and columns count from one, and columns count characters.
fn location(input: &str, offset: usize) -> String {
    let before = &input[..offset];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    format!("line {line}, column {column}")
}

fn lex(input: &str) -> Result<Vec<Spanned>> {
    let mut chars = input.char_indices().peekable();
    let mut tokens = Vec::new();
    while let Some((offset, c)) = chars.next() {
        let token = match c {
            c if c.is_whitespace() => continue,
            // `//` is integer division and `--` is two minus signs.
            '#' => {
                while chars.next_if(|(_, ch)| *ch != '\n').is_some() {}
                continue;
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut name = String::from(c);
                while let Some((_, next)) =
                    chars.next_if(|(_, ch)| ch.is_alphanumeric() || *ch == '_')
                {
                    name.push(next);
                }
                Token::Name(name, false)
            }
            '0'..='9' => {
                let mut number = String::from(c);
                while let Some((_, next)) = chars.next_if(|(_, ch)| ch.is_ascii_digit()) {
                    number.push(next);
                }
                let mut following = chars.clone();
                let decimal = following.next_if(|(_, ch)| *ch == '.').is_some()
                    && following.peek().is_some_and(|(_, ch)| ch.is_ascii_digit());
                if decimal {
                    chars.next();
                    number.push('.');
                    while let Some((_, next)) = chars.next_if(|(_, ch)| ch.is_ascii_digit()) {
                        number.push(next);
                    }
                }
                let mut exponent = chars.clone();
                if exponent
                    .next_if(|(_, ch)| matches!(ch, 'e' | 'E'))
                    .is_some()
                {
                    let sign = exponent.next_if(|(_, ch)| matches!(ch, '+' | '-'));
                    let mut digits = String::new();
                    while let Some((_, next)) = exponent.next_if(|(_, ch)| ch.is_ascii_digit()) {
                        digits.push(next);
                    }
                    if !digits.is_empty() {
                        let sign = sign.map_or(String::new(), |(_, ch)| ch.to_string());
                        return error(format!(
                            "a number cannot have an exponent at {}. Use float(\"{number}e{sign}{digits}\")",
                            location(input, offset)
                        ));
                    }
                }
                Token::Number(number, decimal)
            }
            '\'' | '"' | '`' => {
                let mut value = String::new();
                loop {
                    match chars.next() {
                        Some((_, ch)) if ch == c => break,
                        Some((at, '\\')) => match chars.next() {
                            Some((_, ch)) if ch == c || ch == '\\' => value.push(ch),
                            _ => {
                                return error(format!("invalid escape at {}", location(input, at)));
                            }
                        },
                        Some((_, '\n' | '\r' | '\0')) | None => {
                            return error(format!(
                                "unterminated quoted token at {}",
                                location(input, offset)
                            ));
                        }
                        Some((_, ch)) => value.push(ch),
                    }
                }
                if c == '`' {
                    Token::Name(value, true)
                } else {
                    Token::Text(value)
                }
            }
            _ => {
                const SYMBOLS: &[&str] = &[
                    "...", "==", "!=", "<=", ">=", "//", "{", "}", "[", "]", "(", ")", ".", ",",
                    ":", "|", "+", "-", "*", "/", "%", "<", ">",
                ];
                let Some(symbol) = SYMBOLS
                    .iter()
                    .copied()
                    .find(|s| input[offset..].starts_with(s))
                else {
                    let hint = match c {
                        '=' => ". Use == to compare values, or a colon to name a field",
                        '!' => ". Use not to negate a condition, or != to compare values",
                        '&' => ". Use and to combine conditions",
                        _ => "",
                    };
                    return error(format!(
                        "unexpected character {c:?} at {}{hint}",
                        location(input, offset)
                    ));
                };
                for _ in 1..symbol.len() {
                    chars.next();
                }
                Token::Symbol(symbol)
            }
        };
        tokens.push(Spanned { token, offset });
    }
    tokens.push(Spanned {
        token: Token::End,
        offset: input.len(),
    });
    Ok(tokens)
}

/// Every identifier in the text, which includes each relation it can name.
#[cfg(feature = "duckdb-backend")]
pub(crate) fn identifiers(input: &str) -> Result<std::collections::BTreeSet<String>> {
    Ok(lex(input)?
        .into_iter()
        .filter_map(|token| match token.token {
            Token::Name(name, _) => Some(name),
            _ => None,
        })
        .collect())
}

pub(crate) fn parse(input: &str) -> Result<Document> {
    Parser {
        input,
        tokens: lex(input)?,
        position: 0,
    }
    .document()
}

struct Parser<'a> {
    input: &'a str,
    tokens: Vec<Spanned>,
    position: usize,
}

impl Parser<'_> {
    fn token(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.position + offset)
            .map(|token| &token.token)
            .unwrap_or(&Token::End)
    }

    fn symbol(&self, offset: usize, symbol: &str) -> bool {
        matches!(self.token(offset), Token::Symbol(value) if *value == symbol)
    }

    fn keyword(&self, offset: usize, word: &str) -> bool {
        matches!(self.token(offset), Token::Name(value, false) if value == word)
    }

    fn eat(&mut self, symbol: &str) -> bool {
        let found = self.symbol(0, symbol);
        self.position += usize::from(found);
        found
    }

    fn eat_keyword(&mut self, word: &str) -> bool {
        let found = self.keyword(0, word);
        self.position += usize::from(found);
        found
    }

    fn expect(&mut self, symbol: &str) -> Result<()> {
        if self.eat(symbol) {
            Ok(())
        } else {
            self.fail(format!("expected {symbol:?}"))
        }
    }

    fn expect_keyword(&mut self, word: &str) -> Result<()> {
        if self.eat_keyword(word) {
            Ok(())
        } else {
            self.fail(format!("expected {word:?}"))
        }
    }

    fn fail<T>(&self, message: impl std::fmt::Display) -> Result<T> {
        error(format!(
            "{message} at {}",
            location(self.input, self.tokens[self.position].offset)
        ))
    }

    fn name(&mut self) -> Result<String> {
        let Token::Name(name, _) = self.token(0) else {
            return self.fail("expected an identifier");
        };
        let name = name.clone();
        self.position += 1;
        Ok(name)
    }

    fn document(&mut self) -> Result<Document> {
        let mut bindings = Vec::new();
        loop {
            let query = self.query()?;
            if self.eat_keyword("as") {
                let name = self.name()?;
                bindings.push((name, query));
            } else if self.token(0) == &Token::End {
                return Ok(Document {
                    bindings,
                    result: query,
                });
            } else {
                return self.fail("expected a pipeline stage, document binding, or end of input");
            }
        }
    }

    fn row_alias(&mut self) -> Result<Option<String>> {
        if self.symbol(0, "[") && matches!(self.token(1), Token::Number(..)) {
            return self.fail("cannot index a Bag. Use collect(query) before indexing");
        }
        if self.keyword(0, "as") && self.symbol(1, "[") {
            self.position += 1;
        }
        if self.eat("[") {
            let name = self.name()?;
            self.expect("]")?;
            Ok(Some(name))
        } else {
            Ok(None)
        }
    }

    fn query(&mut self) -> Result<Query> {
        let source = self.name()?;
        let alias = self.row_alias()?;
        let mut stages = Vec::new();
        loop {
            let stage = if self.symbol(0, "{") {
                Stage::Project(self.fields()?)
            } else if self.eat("|") {
                self.stage()?
            } else {
                break;
            };
            stages.push(stage);
        }
        Ok(Query {
            source,
            alias,
            stages,
        })
    }

    fn stage(&mut self) -> Result<Stage> {
        if self.eat_keyword("filter") {
            return Ok(Stage::Filter(self.value(0, false)?));
        }
        if self.eat_keyword("distinct") {
            return Ok(Stage::Distinct);
        }
        if self.eat_keyword("order") {
            self.expect_keyword("by")?;
            let mut keys = Vec::new();
            loop {
                let key = self.value(0, false)?;
                let descending = self.eat_keyword("desc");
                if !descending {
                    self.eat_keyword("asc");
                }
                keys.push((key, descending));
                if !self.eat(",") {
                    break;
                }
            }
            let limit = if self.symbol(0, "|") && self.keyword(1, "limit") {
                self.position += 2;
                Some(self.limit()?)
            } else {
                None
            };
            return Ok(Stage::Order { keys, limit });
        }
        if self.eat_keyword("limit") {
            return Ok(Stage::Limit(self.limit()?));
        }
        if self.keyword(0, "unnest") {
            return self.fail("the unnest stage was renamed to expand. Use | expand items as item");
        }
        if self.eat_keyword("expand") {
            let list = self.value(0, false)?;
            self.expect_keyword("as")?;
            return Ok(Stage::Expand {
                list,
                name: self.name()?,
            });
        }
        if self.eat_keyword("group") {
            let keys = if self.symbol(0, "{") {
                // Keep the original two-block prototype syntax readable.
                self.fields()?
            } else {
                self.expect_keyword("by")?;
                self.group_keys()?
            };
            return Ok(Stage::Aggregate {
                keys,
                values: self.field_block(true)?,
            });
        }
        if self.eat_keyword("stats") {
            return Ok(Stage::Aggregate {
                keys: Vec::new(),
                values: self.field_block(true)?,
            });
        }
        if self.keyword(0, "aggregate") {
            return self.fail("the aggregate stage was renamed to stats. Use | stats { ... }");
        }
        let kind = if self.eat_keyword("left") {
            self.expect_keyword("join")?;
            JoinKind::Left
        } else if self.eat_keyword("join") {
            JoinKind::Inner
        } else {
            return self.fail("expected filter, join, left join, group by, stats, expand, distinct, order, or limit");
        };
        let source = self.name()?;
        let alias = self
            .row_alias()?
            .ok_or_else(|| Error("join requires a right row alias such as [r]".into()))?;
        self.expect_keyword("on")?;
        Ok(Stage::Join {
            kind,
            source,
            alias,
            on: self.value(0, false)?,
        })
    }

    fn group_keys(&mut self) -> Result<Vec<Field>> {
        let mut keys = Vec::new();
        loop {
            // A top-level brace starts the aggregates, even after a bare alias.
            let value = self.value(0, false)?;
            let name = if self.eat_keyword("as") || matches!(self.token(0), Token::Name(..)) {
                self.name()?
            } else {
                match &value {
                    Value::Name(name) | Value::Dot(_, name) => name.clone(),
                    _ => return self.fail("a computed grouping key requires an alias"),
                }
            };
            keys.push(Field::Named(name, value));
            if !self.eat(",") {
                return Ok(keys);
            }
        }
    }

    fn limit(&mut self) -> Result<u64> {
        let Token::Number(raw, false) = self.token(0) else {
            return self.fail("limit requires a nonnegative integer");
        };
        let value = raw
            .parse::<i64>()
            .map_err(|_| Error("limit exceeds the signed 64-bit range".into()))?;
        self.position += 1;
        Ok(value as u64)
    }

    fn fields(&mut self) -> Result<Vec<Field>> {
        self.field_block(false)
    }

    fn field_block(&mut self, aggregates: bool) -> Result<Vec<Field>> {
        self.expect("{")?;
        let mut fields = Vec::new();
        loop {
            let field = if self.eat("...") {
                Field::Spread(self.value(0, true)?)
            } else if matches!(self.token(0), Token::Name(..)) && self.symbol(1, ":") {
                let name = self.name()?;
                self.expect(":")?;
                let value = if aggregates {
                    self.aggregate_value()?
                } else {
                    self.value(0, true)?
                };
                Field::Named(name, value)
            } else if matches!(self.token(0), Token::Name(..))
                && self.symbol(1, "[")
                && matches!(self.token(2), Token::Number(..))
            {
                // items[0] { sku } abbreviates items: items[0] { sku }.
                let name = self.name()?;
                let mut input = Value::Name(name.clone());
                while self.symbol(0, "[") && matches!(self.token(1), Token::Number(..)) {
                    input = self.index(input)?;
                }
                let alias = self.value_alias()?;
                Field::Named(name, Value::Project(Box::new(input), alias, self.fields()?))
            } else {
                let name = self.name()?;
                let projection = if self.projection_at() {
                    let alias = self.value_alias()?;
                    Some((alias, self.fields()?))
                } else {
                    None
                };
                Field::Direct(name, projection)
            };
            fields.push(field);
            if self.eat("}") {
                return Ok(fields);
            }
            self.expect(",")?;
            if self.eat("}") {
                return Ok(fields);
            }
        }
    }

    // The outer call in stats/group collects a value per input row, even
    // inside grouping parentheses. Its arguments are ordinary expressions.
    fn aggregate_value(&mut self) -> Result<Value> {
        if self.eat("(") {
            let value = self.aggregate_value()?;
            self.expect(")")?;
            Ok(value)
        } else if self.keyword(0, "collect") && self.symbol(1, "(") {
            self.position += 2;
            Ok(Value::Call("collect".into(), self.arguments(")")?))
        } else {
            self.value(0, true)
        }
    }

    fn projection_at(&self) -> bool {
        // Explicit "as [" always starts a binding, including malformed aliases.
        if self.keyword(0, "as") && self.symbol(1, "[") {
            return true;
        }
        let offset = usize::from(self.keyword(0, "as"));
        self.symbol(0, "{")
            || (matches!(self.token(offset), Token::Name(..)) && self.symbol(offset + 1, "{"))
            || (self.symbol(offset, "[")
                && matches!(self.token(offset + 1), Token::Name(..))
                && self.symbol(offset + 2, "]")
                && self.symbol(offset + 3, "{"))
    }

    fn value_alias(&mut self) -> Result<Option<Alias>> {
        if self.symbol(0, "{") {
            return Ok(None);
        }
        self.eat_keyword("as");
        let element = self.eat("[");
        let name = self.name()?;
        if element {
            self.expect("]")?;
        }
        Ok(Some(Alias { name, element }))
    }

    fn arguments(&mut self, end: &str) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        if !self.eat(end) {
            loop {
                items.push(self.value(0, true)?);
                if self.eat(end) {
                    break;
                }
                self.expect(",")?;
                if self.eat(end) {
                    break;
                }
            }
        }
        Ok(items)
    }

    fn atom(&mut self, allow_projection: bool) -> Result<Value> {
        if self.eat_keyword("not") {
            return Ok(Value::Unary(
                Unary::Not,
                Box::new(self.value(3, allow_projection)?),
            ));
        }
        if self.eat("-") {
            if matches!(self.token(0), Token::Number(raw, false) if raw == "9223372036854775808") {
                self.position += 1;
                return Ok(Value::Literal(Literal::Integer(i64::MIN)));
            }
            return Ok(Value::Unary(
                Unary::Minus,
                Box::new(self.value(7, allow_projection)?),
            ));
        }
        if self.eat("+") {
            return Ok(Value::Unary(
                Unary::Plus,
                Box::new(self.value(7, allow_projection)?),
            ));
        }
        if self.eat("(") {
            let expr = self.value(0, true)?;
            self.expect(")")?;
            return Ok(expr);
        }
        if self.eat("[") {
            return Ok(Value::List(self.arguments("]")?));
        }
        if allow_projection && self.symbol(0, "{") {
            return Ok(Value::Object(self.fields()?));
        }
        let token = self.token(0).clone();
        match token {
            Token::Name(name, quoted) => {
                self.position += 1;
                match (quoted, name.as_str()) {
                    (false, "true") => Ok(Value::Literal(Literal::Boolean(true))),
                    (false, "false") => Ok(Value::Literal(Literal::Boolean(false))),
                    (false, "null") => Ok(Value::Literal(Literal::Null)),
                    (false, "collect") if self.eat("(") => {
                        let query = self.query()?;
                        self.expect(")")?;
                        Ok(Value::Collect(Box::new(query)))
                    }
                    _ if self.eat("(") => Ok(Value::Call(name, self.arguments(")")?)),
                    _ => Ok(Value::Name(name)),
                }
            }
            Token::Text(text) => {
                self.position += 1;
                Ok(Value::Literal(Literal::String(text)))
            }
            Token::Number(raw, decimal) => {
                let literal = if decimal {
                    Literal::Decimal(raw)
                } else {
                    // A whole number beyond 64 bits is a Decimal, as in input files.
                    raw.parse()
                        .map_or_else(|_| Literal::Decimal(format!("{raw}.0")), Literal::Integer)
                };
                self.position += 1;
                Ok(Value::Literal(literal))
            }
            _ => self.fail("expected a value expression"),
        }
    }

    fn binary(&self) -> Option<(u8, Binary)> {
        Some(match self.token(0) {
            Token::Name(name, false) if name == "or" => (1, Binary::Or),
            Token::Name(name, false) if name == "and" => (2, Binary::And),
            Token::Symbol("==") => (4, Binary::Eq),
            Token::Symbol("!=") => (4, Binary::Ne),
            Token::Symbol("<") => (4, Binary::Lt),
            Token::Symbol("<=") => (4, Binary::Le),
            Token::Symbol(">") => (4, Binary::Gt),
            Token::Symbol(">=") => (4, Binary::Ge),
            Token::Symbol("+") => (5, Binary::Add),
            Token::Symbol("-") => (5, Binary::Sub),
            Token::Symbol("*") => (6, Binary::Mul),
            Token::Symbol("/") => (6, Binary::Div),
            Token::Symbol("//") => (6, Binary::Quotient),
            Token::Symbol("%") => (6, Binary::Remainder),
            _ => return None,
        })
    }

    fn index(&mut self, input: Value) -> Result<Value> {
        self.expect("[")?;
        let Token::Number(raw, false) = self.token(0) else {
            return self.fail("List index must be a nonnegative integer literal");
        };
        let index = raw
            .parse::<i64>()
            .map_err(|_| Error("List index exceeds the signed 64-bit range".into()))?;
        self.position += 1;
        self.expect("]")?;
        Ok(Value::Index(Box::new(input), index as u64))
    }

    fn value(&mut self, minimum: u8, allow_projection: bool) -> Result<Value> {
        let mut left = self.atom(allow_projection)?;
        loop {
            left = if self.eat(".") {
                Value::Dot(Box::new(left), self.name()?)
            } else if allow_projection && self.projection_at() {
                let alias = self.value_alias()?;
                Value::Project(Box::new(left), alias, self.fields()?)
            } else if self.symbol(0, "[") {
                self.index(left)?
            } else {
                break;
            };
        }
        let mut compared = false;
        loop {
            if minimum <= 4 && self.eat_keyword("is") {
                if compared {
                    return self.fail("comparisons cannot be chained");
                }
                let operator = if self.eat_keyword("not") {
                    Unary::IsNotNull
                } else {
                    Unary::IsNull
                };
                self.expect_keyword("null")?;
                left = Value::Unary(operator, Box::new(left));
                compared = true;
            } else if let Some((priority, operator)) =
                self.binary().filter(|(priority, _)| *priority >= minimum)
            {
                if priority == 4 && compared {
                    return self.fail("comparisons cannot be chained");
                }
                compared |= priority == 4;
                self.position += 1;
                let right = self.value(priority + 1, allow_projection)?;
                left = Value::Binary(operator, Box::new(left), Box::new(right));
            } else {
                return Ok(left);
            }
        }
    }
}
