//! A read-in-place parser for flattened device trees (FDT/DTB, the blob
//! U-Boot and QEMU hand to a kernel). From scratch and dependency-free
//! like the rest of the tree: no allocation, no copies; every query
//! walks the blob where the bootloader left it. That makes it equally
//! at home in the kernel at boot and in host tests against real `.dtb`
//! files (`cargo test -p thyra-fdt`).
//!
//! Format (devicetree spec, chapter 5): a big-endian header (magic
//! 0xd00dfeed), a structure block of BEGIN_NODE/PROP/END_NODE tokens,
//! and a strings block holding deduplicated property names.

#![cfg_attr(not(test), no_std)]

pub const MAGIC: u32 = 0xd00d_feed;
/// Sanity cap: no plausible DTB is this large; a bogus pointer is.
const MAX_SIZE: usize = 16 * 1024 * 1024;

const TOK_BEGIN_NODE: u32 = 1;
const TOK_END_NODE: u32 = 2;
const TOK_PROP: u32 = 3;
const TOK_NOP: u32 = 4;
const TOK_END: u32 = 9;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FdtError {
    BadMagic,
    Truncated,
    /// Structure block is malformed (unknown token, bad offsets).
    Malformed,
    /// Header version older than the last compatible version we speak.
    BadVersion,
}

#[derive(Clone, Copy)]
pub struct Fdt<'a> {
    data: &'a [u8],
    strings: usize,
    strings_size: usize,
    structs: usize,
    structs_end: usize,
}

fn be32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(off)?,
        *b.get(off + 1)?,
        *b.get(off + 2)?,
        *b.get(off + 3)?,
    ]))
}

impl<'a> Fdt<'a> {
    /// Parse a blob already in memory (host tests, embedded fallbacks).
    pub fn new(data: &'a [u8]) -> Result<Fdt<'a>, FdtError> {
        if be32(data, 0).ok_or(FdtError::Truncated)? != MAGIC {
            return Err(FdtError::BadMagic);
        }
        let total = be32(data, 4).ok_or(FdtError::Truncated)? as usize;
        if total > data.len() || total < 40 {
            return Err(FdtError::Truncated);
        }
        // last_comp_version: the oldest version this blob is compatible
        // with; we speak version 16 (unchanged since 2009).
        if be32(data, 24).ok_or(FdtError::Truncated)? > 17 {
            return Err(FdtError::BadVersion);
        }
        let structs = be32(data, 8).ok_or(FdtError::Truncated)? as usize;
        let strings = be32(data, 12).ok_or(FdtError::Truncated)? as usize;
        let strings_size = be32(data, 32).ok_or(FdtError::Truncated)? as usize;
        let structs_size = be32(data, 36).ok_or(FdtError::Truncated)? as usize;
        if structs + structs_size > total || strings + strings_size > total {
            return Err(FdtError::Truncated);
        }
        Ok(Fdt {
            data: &data[..total],
            strings,
            strings_size,
            structs,
            structs_end: structs + structs_size,
        })
    }

    /// Parse a blob at a raw address (the register the bootloader
    /// passed).
    ///
    /// # Safety
    /// `addr` must point to a readable mapping at least as large as the
    /// blob's self-declared `totalsize`.
    pub unsafe fn from_addr(addr: usize) -> Result<Fdt<'static>, FdtError> {
        let head = core::slice::from_raw_parts(addr as *const u8, 8);
        if be32(head, 0) != Some(MAGIC) {
            return Err(FdtError::BadMagic);
        }
        let total = be32(head, 4).ok_or(FdtError::Truncated)? as usize;
        if total < 40 || total > MAX_SIZE {
            return Err(FdtError::Truncated);
        }
        Fdt::new(core::slice::from_raw_parts(addr as *const u8, total))
    }

    pub fn total_size(&self) -> usize {
        self.data.len()
    }

    pub fn root(&self) -> Result<Node<'a>, FdtError> {
        let mut pos = self.structs;
        loop {
            match self.token(pos)? {
                (TOK_NOP, next) => pos = next,
                (TOK_BEGIN_NODE, _) => return Ok(Node { fdt: *self, at: pos }),
                _ => return Err(FdtError::Malformed),
            }
        }
    }

    /// Look a node up by absolute path ("/soc/serial@10000000").
    pub fn find(&self, path: &str) -> Result<Option<Node<'a>>, FdtError> {
        let mut node = self.root()?;
        for comp in path.split('/').filter(|c| !c.is_empty()) {
            let mut next = None;
            let mut it = node.children();
            while let Some(child) = it.next()? {
                // Both "serial@10000000" and its unit-address-less
                // spelling "serial" match, the way /bin/dtc resolves.
                let name = child.name();
                if name == comp || name.split('@').next() == Some(comp) {
                    next = Some(child);
                    break;
                }
            }
            match next {
                Some(n) => node = n,
                None => return Ok(None),
            }
        }
        Ok(Some(node))
    }

    /// Depth-first walk over every node: `f(depth, node)`; return false
    /// from `f` to stop.
    pub fn walk(&self, mut f: impl FnMut(usize, Node<'a>) -> bool) -> Result<(), FdtError> {
        let mut pos = self.structs;
        let mut depth = 0usize;
        loop {
            match self.token(pos)? {
                (TOK_BEGIN_NODE, _) => {
                    if !f(depth, Node { fdt: *self, at: pos }) {
                        return Ok(());
                    }
                    depth += 1;
                    pos = self.skip_node_header(pos)?;
                }
                (TOK_PROP, _) => pos = self.skip_prop(pos)?,
                (TOK_END_NODE, next) => {
                    depth = depth.checked_sub(1).ok_or(FdtError::Malformed)?;
                    pos = next;
                }
                (TOK_NOP, next) => pos = next,
                (TOK_END, _) => return Ok(()),
                _ => return Err(FdtError::Malformed),
            }
        }
    }

    /// All nodes whose `compatible` list contains `needle`:
    /// `f(node) -> keep going?`.
    pub fn find_compatible(
        &self,
        needle: &str,
        mut f: impl FnMut(Node<'a>) -> bool,
    ) -> Result<(), FdtError> {
        self.walk(|_, node| {
            match node.prop_str_list_contains("compatible", needle) {
                Ok(true) => f(node),
                _ => true,
            }
        })
    }

    // ---- token plumbing ----------------------------------------------------

    /// The token at `pos` and the position just after it (for tokens
    /// with no payload).
    fn token(&self, pos: usize) -> Result<(u32, usize), FdtError> {
        if pos + 4 > self.structs_end {
            return Err(FdtError::Malformed);
        }
        let t = be32(self.data, pos).ok_or(FdtError::Truncated)?;
        Ok((t, pos + 4))
    }

    /// Past a BEGIN_NODE token and its NUL-padded name.
    fn skip_node_header(&self, pos: usize) -> Result<usize, FdtError> {
        let name_start = pos + 4;
        let mut end = name_start;
        loop {
            match self.data.get(end) {
                Some(0) => break,
                Some(_) => end += 1,
                None => return Err(FdtError::Truncated),
            }
            if end > self.structs_end {
                return Err(FdtError::Malformed);
            }
        }
        Ok((end + 1).next_multiple_of(4))
    }

    /// Past a PROP token, its header and padded payload.
    fn skip_prop(&self, pos: usize) -> Result<usize, FdtError> {
        let len = be32(self.data, pos + 4).ok_or(FdtError::Truncated)? as usize;
        Ok((pos + 12 + len).next_multiple_of(4))
    }

    fn string_at(&self, off: usize) -> Result<&'a str, FdtError> {
        let start = self.strings + off;
        let region = self
            .data
            .get(start..self.strings + self.strings_size)
            .ok_or(FdtError::Truncated)?;
        let end = region.iter().position(|&b| b == 0).ok_or(FdtError::Malformed)?;
        core::str::from_utf8(&region[..end]).map_err(|_| FdtError::Malformed)
    }
}

/// A node, identified by its BEGIN_NODE token's offset. Cheap to copy;
/// all reads go back to the blob.
#[derive(Clone, Copy)]
pub struct Node<'a> {
    fdt: Fdt<'a>,
    at: usize,
}

impl<'a> Node<'a> {
    /// The node's name including any unit address ("serial@10000000");
    /// the root's name is empty.
    pub fn name(&self) -> &'a str {
        let start = self.at + 4;
        let region = &self.fdt.data[start..self.fdt.structs_end];
        let end = region.iter().position(|&b| b == 0).unwrap_or(0);
        core::str::from_utf8(&region[..end]).unwrap_or("?")
    }

    /// Iterate this node's properties.
    pub fn properties(&self) -> PropIter<'a> {
        PropIter { fdt: self.fdt, pos: self.fdt.skip_node_header(self.at).unwrap_or(usize::MAX) }
    }

    /// Iterate this node's immediate children.
    pub fn children(&self) -> ChildIter<'a> {
        ChildIter { fdt: self.fdt, pos: self.fdt.skip_node_header(self.at).unwrap_or(usize::MAX), depth: 0 }
    }

    /// A property's raw payload.
    pub fn prop(&self, name: &str) -> Result<Option<&'a [u8]>, FdtError> {
        let mut it = self.properties();
        while let Some(p) = it.next()? {
            if p.name == name {
                return Ok(Some(p.data));
            }
        }
        Ok(None)
    }

    /// A property holding one big-endian u32.
    pub fn prop_u32(&self, name: &str) -> Result<Option<u32>, FdtError> {
        Ok(self.prop(name)?.and_then(|d| be32(d, 0)))
    }

    /// A property holding one NUL-terminated string.
    pub fn prop_str(&self, name: &str) -> Result<Option<&'a str>, FdtError> {
        let Some(d) = self.prop(name)? else { return Ok(None) };
        let end = d.iter().position(|&b| b == 0).unwrap_or(d.len());
        Ok(core::str::from_utf8(&d[..end]).ok())
    }

    /// Does a string-list property ("compatible") contain `needle`?
    pub fn prop_str_list_contains(&self, name: &str, needle: &str) -> Result<bool, FdtError> {
        let Some(d) = self.prop(name)? else { return Ok(false) };
        Ok(d.split(|&b| b == 0).any(|s| s == needle.as_bytes()))
    }

    /// Decode `reg` as (address, size) pairs using the given cell
    /// counts (from the PARENT's #address-cells/#size-cells; QEMU and
    /// most SoCs use 2/2 at the root, 1/1 or 2/2 under /soc):
    /// `f(address, size) -> keep going?`.
    pub fn reg(
        &self,
        address_cells: u32,
        size_cells: u32,
        mut f: impl FnMut(u64, u64) -> bool,
    ) -> Result<(), FdtError> {
        let Some(d) = self.prop("reg")? else { return Ok(()) };
        let (ac, sc) = (address_cells as usize, size_cells as usize);
        if ac == 0 || ac > 2 || sc > 2 {
            return Err(FdtError::Malformed);
        }
        let stride = (ac + sc) * 4;
        let mut off = 0;
        while off + stride <= d.len() {
            let mut addr = 0u64;
            for i in 0..ac {
                addr = addr << 32 | be32(d, off + i * 4).ok_or(FdtError::Truncated)? as u64;
            }
            let mut size = 0u64;
            for i in 0..sc {
                size = size << 32 | be32(d, off + (ac + i) * 4).ok_or(FdtError::Truncated)? as u64;
            }
            if !f(addr, size) {
                return Ok(());
            }
            off += stride;
        }
        Ok(())
    }
}

pub struct Prop<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
}

/// Not a `core::iter::Iterator`: each step can fail on a malformed
/// blob, and hiding that would turn corruption into silent truncation.
pub struct PropIter<'a> {
    fdt: Fdt<'a>,
    pos: usize,
}

impl<'a> PropIter<'a> {
    pub fn next(&mut self) -> Result<Option<Prop<'a>>, FdtError> {
        loop {
            match self.fdt.token(self.pos)? {
                (TOK_PROP, _) => {
                    let len = be32(self.fdt.data, self.pos + 4).ok_or(FdtError::Truncated)? as usize;
                    let nameoff = be32(self.fdt.data, self.pos + 8).ok_or(FdtError::Truncated)? as usize;
                    let start = self.pos + 12;
                    let data = self
                        .fdt
                        .data
                        .get(start..start + len)
                        .ok_or(FdtError::Truncated)?;
                    let name = self.fdt.string_at(nameoff)?;
                    self.pos = self.fdt.skip_prop(self.pos)?;
                    return Ok(Some(Prop { name, data }));
                }
                (TOK_NOP, next) => self.pos = next,
                // Properties always precede children; anything else
                // ends the property run.
                _ => return Ok(None),
            }
        }
    }
}

pub struct ChildIter<'a> {
    fdt: Fdt<'a>,
    pos: usize,
    depth: usize,
}

impl<'a> ChildIter<'a> {
    pub fn next(&mut self) -> Result<Option<Node<'a>>, FdtError> {
        loop {
            match self.fdt.token(self.pos)? {
                (TOK_PROP, _) => self.pos = self.fdt.skip_prop(self.pos)?,
                (TOK_NOP, next) => self.pos = next,
                (TOK_BEGIN_NODE, _) => {
                    if self.depth == 0 {
                        let node = Node { fdt: self.fdt, at: self.pos };
                        self.depth += 1;
                        self.pos = self.fdt.skip_node_header(self.pos)?;
                        return Ok(Some(node));
                    }
                    self.depth += 1;
                    self.pos = self.fdt.skip_node_header(self.pos)?;
                }
                (TOK_END_NODE, next) => {
                    if self.depth == 0 {
                        return Ok(None); // closed the parent
                    }
                    self.depth -= 1;
                    self.pos = next;
                }
                (TOK_END, _) => return Ok(None),
                _ => return Err(FdtError::Malformed),
            }
        }
    }
}

#[cfg(test)]
mod tests;
