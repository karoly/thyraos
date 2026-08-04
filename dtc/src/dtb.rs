//! Serialize a parsed tree to a flattened device tree blob, so a board
//! whose truth is `board.dts` can ALSO carry a real FDT: the runtime
//! `/dt` view is then identical whether the tree came from firmware or
//! from the build. Format per the devicetree spec chapter 5, version
//! 17 (compatible back to 16); cells are emitted as 32-bit, which is
//! what every value our subset accepts fits into.

use crate::{Node, Value};

const MAGIC: u32 = 0xd00d_feed;
const TOK_BEGIN_NODE: u32 = 1;
const TOK_END_NODE: u32 = 2;
const TOK_PROP: u32 = 3;
const TOK_END: u32 = 9;

#[derive(Debug)]
pub struct DtbError(pub String);

impl std::fmt::Display for DtbError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "dtb: {}", self.0)
    }
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pad4(out: &mut Vec<u8>) {
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// Property names live in a deduplicated strings block.
struct Strings {
    data: Vec<u8>,
}

impl Strings {
    fn offset_of(&mut self, name: &str) -> u32 {
        let needle = name.as_bytes();
        let mut off = 0;
        while off < self.data.len() {
            let end = off + self.data[off..].iter().position(|&b| b == 0).unwrap();
            if &self.data[off..end] == needle {
                return off as u32;
            }
            off = end + 1;
        }
        let at = self.data.len() as u32;
        self.data.extend_from_slice(needle);
        self.data.push(0);
        at
    }
}

fn emit_node(node: &Node, name: &str, strc: &mut Vec<u8>, strings: &mut Strings) -> Result<(), DtbError> {
    push_u32(strc, TOK_BEGIN_NODE);
    strc.extend_from_slice(name.as_bytes());
    strc.push(0);
    pad4(strc);
    for (pname, value) in &node.props {
        let payload: Vec<u8> = match value {
            Value::Empty => Vec::new(),
            Value::Strings(list) => {
                let mut v = Vec::new();
                for s in list {
                    v.extend_from_slice(s.as_bytes());
                    v.push(0);
                }
                v
            }
            Value::Cells(cells) => {
                let mut v = Vec::new();
                for &c in cells {
                    let c32: u32 = c
                        .try_into()
                        .map_err(|_| DtbError(format!("'{pname}': cell {c:#x} exceeds 32 bits")))?;
                    v.extend_from_slice(&c32.to_be_bytes());
                }
                v
            }
        };
        push_u32(strc, TOK_PROP);
        push_u32(strc, payload.len() as u32);
        push_u32(strc, strings.offset_of(pname));
        strc.extend_from_slice(&payload);
        pad4(strc);
    }
    for child in &node.children {
        emit_node(child, &child.name, strc, strings)?;
    }
    push_u32(strc, TOK_END_NODE);
    Ok(())
}

/// The whole blob for a root node.
pub fn to_dtb(root: &Node) -> Result<Vec<u8>, DtbError> {
    let mut strc = Vec::new();
    let mut strings = Strings { data: Vec::new() };
    emit_node(root, "", &mut strc, &mut strings)?; // root's name is empty
    push_u32(&mut strc, TOK_END);

    const HEADER: usize = 40;
    const MEMRSV: usize = 16; // one all-zero terminator entry
    let off_struct = HEADER + MEMRSV;
    let off_strings = off_struct + strc.len();
    let total = off_strings + strings.data.len();

    let mut out = Vec::with_capacity(total);
    push_u32(&mut out, MAGIC);
    push_u32(&mut out, total as u32);
    push_u32(&mut out, off_struct as u32);
    push_u32(&mut out, off_strings as u32);
    push_u32(&mut out, HEADER as u32); // memory reservation block
    push_u32(&mut out, 17); // version
    push_u32(&mut out, 16); // last compatible version
    push_u32(&mut out, 0); // boot cpu
    push_u32(&mut out, strings.data.len() as u32);
    push_u32(&mut out, strc.len() as u32);
    out.extend_from_slice(&[0u8; MEMRSV]);
    out.extend_from_slice(&strc);
    out.extend_from_slice(&strings.data);
    Ok(out)
}
