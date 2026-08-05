//! The host side of ThyraOS's device-tree story: a parser for a
//! deliberate subset of the `.dts` grammar, and a code generator that
//! turns a board's tree into the `hal::dt` consts its board crate
//! exports. Runs from `build.rs`, so a typo'd tree fails the *build*,
//! never the boot; that property is the whole point of the baked path.
//!
//! Subset: `/dts-v1/;`, nested nodes, properties holding strings,
//! string lists, `<...>` cells (hex/decimal) or nothing (boolean),
//! `//` and `/* */` comments. Deliberately absent: includes, the C
//! preprocessor, labels/phandles, overlays, /delete-node/. Boards
//! needing those are describing policy, not wiring.
//!
//! The binding vocabulary the generator understands is documented in
//! [`codegen`].

pub mod codegen;
pub mod dtb;

#[derive(Debug, PartialEq)]
pub enum Value {
    /// Property with no value: a boolean flag.
    Empty,
    Strings(Vec<String>),
    Cells(Vec<u64>),
}

#[derive(Debug)]
pub struct Node {
    pub name: String,
    pub props: Vec<(String, Value)>,
    pub children: Vec<Node>,
}

impl Node {
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn prop(&self, name: &str) -> Option<&Value> {
        self.props.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    pub fn str_prop(&self, name: &str) -> Option<&str> {
        match self.prop(name)? {
            Value::Strings(s) => s.first().map(|s| s.as_str()),
            _ => None,
        }
    }

    pub fn strings(&self, name: &str) -> Option<&[String]> {
        match self.prop(name)? {
            Value::Strings(s) => Some(s),
            _ => None,
        }
    }

    pub fn cells(&self, name: &str) -> Option<&[u64]> {
        match self.prop(name)? {
            Value::Cells(c) => Some(c),
            _ => None,
        }
    }

    pub fn cell(&self, name: &str) -> Option<u64> {
        self.cells(name)?.first().copied()
    }

    pub fn flag(&self, name: &str) -> bool {
        matches!(self.prop(name), Some(Value::Empty))
    }
}

#[derive(Debug)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "dts line {}: {}", self.line, self.message)
    }
}

struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
    line: usize,
}

#[derive(Debug, PartialEq, Clone)]
enum Tok {
    Ident(String),
    Str(String),
    Cells(Vec<u64>),
    LBrace,
    RBrace,
    Semi,
    Eq,
    Comma,
    Eof,
}

impl<'a> Lexer<'a> {
    fn err(&self, message: impl Into<String>) -> ParseError {
        ParseError { line: self.line, message: message.into() }
    }

    fn skip_ws(&mut self) -> Result<(), ParseError> {
        loop {
            match self.src.get(self.pos) {
                Some(b'\n') => {
                    self.line += 1;
                    self.pos += 1;
                }
                Some(c) if c.is_ascii_whitespace() => self.pos += 1,
                Some(b'/') if self.src.get(self.pos + 1) == Some(&b'/') => {
                    while !matches!(self.src.get(self.pos), None | Some(b'\n')) {
                        self.pos += 1;
                    }
                }
                Some(b'/') if self.src.get(self.pos + 1) == Some(&b'*') => {
                    self.pos += 2;
                    loop {
                        match self.src.get(self.pos) {
                            None => return Err(self.err("unterminated comment")),
                            Some(b'\n') => self.line += 1,
                            Some(b'*') if self.src.get(self.pos + 1) == Some(&b'/') => {
                                self.pos += 2;
                                break;
                            }
                            _ => {}
                        }
                        self.pos += 1;
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn next(&mut self) -> Result<Tok, ParseError> {
        self.skip_ws()?;
        let Some(&c) = self.src.get(self.pos) else { return Ok(Tok::Eof) };
        match c {
            b'{' => {
                self.pos += 1;
                Ok(Tok::LBrace)
            }
            b'}' => {
                self.pos += 1;
                Ok(Tok::RBrace)
            }
            b';' => {
                self.pos += 1;
                Ok(Tok::Semi)
            }
            b'=' => {
                self.pos += 1;
                Ok(Tok::Eq)
            }
            b',' => {
                self.pos += 1;
                Ok(Tok::Comma)
            }
            b'"' => {
                self.pos += 1;
                let start = self.pos;
                while self.src.get(self.pos).is_some_and(|&b| b != b'"') {
                    if self.src[self.pos] == b'\n' {
                        return Err(self.err("newline inside string"));
                    }
                    self.pos += 1;
                }
                if self.src.get(self.pos).is_none() {
                    return Err(self.err("unterminated string"));
                }
                let s = String::from_utf8_lossy(&self.src[start..self.pos]).into_owned();
                self.pos += 1;
                Ok(Tok::Str(s))
            }
            b'<' => {
                self.pos += 1;
                let mut cells = Vec::new();
                loop {
                    self.skip_ws()?;
                    match self.src.get(self.pos) {
                        Some(b'>') => {
                            self.pos += 1;
                            return Ok(Tok::Cells(cells));
                        }
                        Some(_) => {
                            let start = self.pos;
                            while self
                                .src
                                .get(self.pos)
                                .is_some_and(|&b| !b.is_ascii_whitespace() && b != b'>')
                            {
                                self.pos += 1;
                            }
                            let word = std::str::from_utf8(&self.src[start..self.pos])
                                .map_err(|_| self.err("bad cell"))?;
                            let v = if let Some(hex) = word.strip_prefix("0x") {
                                u64::from_str_radix(hex, 16)
                            } else {
                                word.parse()
                            }
                            .map_err(|_| self.err(format!("bad cell value '{word}'")))?;
                            cells.push(v);
                        }
                        None => return Err(self.err("unterminated cell list")),
                    }
                }
            }
            c if c == b'/' || c.is_ascii_alphanumeric() || c == b'_' || c == b'#' => {
                let start = self.pos;
                while self.src.get(self.pos).is_some_and(|&b| {
                    b.is_ascii_alphanumeric() || b"_,.+-@#/".contains(&b)
                }) {
                    self.pos += 1;
                }
                Ok(Tok::Ident(
                    String::from_utf8_lossy(&self.src[start..self.pos]).into_owned(),
                ))
            }
            c => Err(self.err(format!("unexpected character '{}'", c as char))),
        }
    }
}

/// Parse a dts source into its root node.
pub fn parse(src: &str) -> Result<Node, ParseError> {
    let mut lx = Lexer { src: src.as_bytes(), pos: 0, line: 1 };
    // Optional `/dts-v1/;` header.
    let save = (lx.pos, lx.line);
    if matches!(lx.next()?, Tok::Ident(v) if v == "/dts-v1/") {
        if lx.next()? != Tok::Semi {
            return Err(lx.err("expected ';' after /dts-v1/"));
        }
    } else {
        (lx.pos, lx.line) = save;
    }
    match lx.next()? {
        Tok::Ident(v) if v == "/" => {}
        t => return Err(lx.err(format!("expected root node '/', got {t:?}"))),
    }
    if lx.next()? != Tok::LBrace {
        return Err(lx.err("expected '{' after '/'"));
    }
    let root = parse_body(&mut lx, "/".into())?;
    if lx.next()? != Tok::Semi {
        return Err(lx.err("expected ';' after root node"));
    }
    match lx.next()? {
        Tok::Eof => Ok(root),
        t => Err(lx.err(format!("trailing input: {t:?}"))),
    }
}

/// Parse a node body after its '{'; consumes the closing '}'.
fn parse_body(lx: &mut Lexer, name: String) -> Result<Node, ParseError> {
    let mut node = Node { name, props: Vec::new(), children: Vec::new() };
    loop {
        match lx.next()? {
            Tok::RBrace => return Ok(node),
            Tok::Ident(id) => match lx.next()? {
                // `ident { ... };` is a child node.
                Tok::LBrace => {
                    let child = parse_body(lx, id)?;
                    if lx.next()? != Tok::Semi {
                        return Err(lx.err(format!("expected ';' after node '{}'", child.name)));
                    }
                    node.children.push(child);
                }
                // `ident;` is a boolean property.
                Tok::Semi => node.props.push((id, Value::Empty)),
                // `ident = value [, value]*;`
                Tok::Eq => {
                    let mut strings = Vec::new();
                    let mut cells: Option<Vec<u64>> = None;
                    loop {
                        match lx.next()? {
                            Tok::Str(s) => strings.push(s),
                            Tok::Cells(c) => cells = Some(c),
                            t => return Err(lx.err(format!("bad value for '{id}': {t:?}"))),
                        }
                        match lx.next()? {
                            Tok::Comma => continue,
                            Tok::Semi => break,
                            t => return Err(lx.err(format!("expected ',' or ';': {t:?}"))),
                        }
                    }
                    let value = match (strings.is_empty(), cells) {
                        (false, None) => Value::Strings(strings),
                        (true, Some(c)) => Value::Cells(c),
                        _ => return Err(lx.err(format!("mixed value types for '{id}'"))),
                    };
                    node.props.push((id, value));
                }
                t => return Err(lx.err(format!("after '{id}': unexpected {t:?}"))),
            },
            t => return Err(lx.err(format!("in node body: unexpected {t:?}"))),
        }
    }
}

#[cfg(test)]
mod tests;

/// The whole board-crate build step as one call: every dts board's
/// `build.rs` is `fn main() { thyra_dtc::build_board() }`. Reads
/// `../board.dts`, writes the generated consts and the DTB into
/// OUT_DIR for `thyra_hal::board_from_dts!` to include.
pub fn build_board() {
    let dts = "../board.dts";
    println!("cargo:rerun-if-changed={dts}");
    let src = std::fs::read_to_string(dts).expect("read board.dts");
    let tree = parse(&src).unwrap_or_else(|e| panic!("{e}"));
    let code = codegen::board_consts(&tree).unwrap_or_else(|e| panic!("{e}"));
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let out = std::path::Path::new(&out_dir);
    std::fs::write(out.join("board_dt.rs"), code).expect("write generated consts");
    // The same tree as a real FDT, so the runtime /dt view is
    // identical whether a board's tree came from firmware or the build.
    let blob = dtb::to_dtb(&tree).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(out.join("board.dtb"), blob).expect("write dtb");
}
