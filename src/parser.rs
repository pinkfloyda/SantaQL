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
    Unnest {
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

fn lex(input: &str) -> Result<Vec<Spanned>> {
    let mut chars = input.char_indices().peekable();
    let mut tokens = Vec::new();
    while let Some((offset, c)) = chars.next() {
        let token = match c {
            c if c.is_whitespace() => continue,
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
                Token::Number(number, decimal)
            }
            '\'' | '"' | '`' => {
                let mut value = String::new();
                loop {
                    match chars.next() {
                        Some((_, ch)) if ch == c => break,
                        Some((at, '\\')) => match chars.next() {
                            Some((_, ch)) if ch == c || ch == '\\' => value.push(ch),
                            _ => return error(format!("invalid escape at byte {at}")),
                        },
                        Some((_, '\n' | '\r' | '\0')) | None => {
                            return error(format!("unterminated quoted token at byte {offset}"));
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
                    return error(format!("unexpected character {c:?} at byte {offset}"));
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

pub(crate) fn parse(input: &str) -> Result<Document> {
    Parser {
        tokens: lex(input)?,
        position: 0,
    }
    .document()
}

struct Parser {
    tokens: Vec<Spanned>,
    position: usize,
}

impl Parser {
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
            "{message} at byte {}",
            self.tokens[self.position].offset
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
        if self.eat_keyword("unnest") {
            let list = self.value(0, false)?;
            self.expect_keyword("as")?;
            return Ok(Stage::Unnest {
                list,
                name: self.name()?,
            });
        }
        if self.eat_keyword("group") {
            return Ok(Stage::Aggregate {
                keys: self.fields()?,
                values: self.fields()?,
            });
        }
        if self.eat_keyword("aggregate") {
            return Ok(Stage::Aggregate {
                keys: Vec::new(),
                values: self.fields()?,
            });
        }
        let kind = if self.eat_keyword("left") {
            self.expect_keyword("join")?;
            JoinKind::Left
        } else if self.eat_keyword("join") {
            JoinKind::Inner
        } else {
            return self.fail("expected filter, join, left join, group, aggregate, unnest, distinct, order, or limit");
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
        self.expect("{")?;
        let mut fields = Vec::new();
        loop {
            let field = if self.eat("...") {
                Field::Spread(self.value(0, true)?)
            } else if matches!(self.token(0), Token::Name(..)) && self.symbol(1, ":") {
                let name = self.name()?;
                self.expect(":")?;
                Field::Named(name, self.value(0, true)?)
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

    fn projection_at(&self) -> bool {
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
                    check_decimal_literal(&raw)?;
                    Literal::Decimal(raw)
                } else {
                    Literal::Integer(
                        raw.parse()
                            .map_err(|_| Error("Integer literal is out of range".into()))?,
                    )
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

    fn value(&mut self, minimum: u8, allow_projection: bool) -> Result<Value> {
        let mut left = self.atom(allow_projection)?;
        while self.symbol(0, ".") || (allow_projection && self.projection_at()) {
            left = if self.eat(".") {
                Value::Dot(Box::new(left), self.name()?)
            } else {
                let alias = self.value_alias()?;
                Value::Project(Box::new(left), alias, self.fields()?)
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

fn check_decimal_literal(literal: &str) -> Result<()> {
    let (whole, fraction) = literal
        .split_once('.')
        .expect("decimal token contains a dot");
    let whole = whole.trim_start_matches('0');
    let rounds_out_of_range = whole.len() == 29
        && whole.bytes().all(|digit| digit == b'9')
        && fraction
            .as_bytes()
            .get(9)
            .is_some_and(|digit| *digit >= b'5')
        && fraction.as_bytes()[..9].iter().all(|digit| *digit == b'9');
    if whole.len() > 29 || rounds_out_of_range {
        return error("Decimal literal is out of range for precision 38 and scale 9");
    }
    Ok(())
}
