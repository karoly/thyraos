//! `#[task]` — declare a function as a ThyraOS task.
//!
//! ```ignore
//! #[task(prio = 2, stack = 8192)]                      // Placement::Any
//! fn blinky() { ... }
//!
//! #[task(prio = 3, stack = 4096, arg = 1, on = cluster(1))]
//! fn worker(me: usize) { ... }
//!
//! #[task(name = "ping", prio = 2, stack = 4096, arg = 0, on = core(0))]
//! #[task(name = "pong", prio = 2, stack = 4096, arg = 1, on = core(0))]
//! fn player(me: usize) { ... }                          // one fn, two tasks
//! ```
//!
//! Each use expands to a `Task<STACK>` slot plus a spawn hook registered in
//! the `.thyra_tasks` linker section; the kernel's `spawn_registered` walks
//! that section at boot, so there is no central task list to maintain.
//! `on =` accepts `any`, `core(N)`, `cluster(N)`, or any expression that
//! evaluates to a `Placement` (e.g. `on = my_placement()`).
//!
//! Hand-rolled on bare `proc_macro` (no syn/quote): the grammar is small
//! and the zero-dependency build is worth it.

use proc_macro::{Delimiter, TokenStream, TokenTree};

#[proc_macro_attribute]
pub fn task(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_args(attr);

    let get = |key: &str| -> Option<String> {
        args.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    };
    let prio = get("prio").expect("#[task] requires `prio = <expr>`");
    let stack = get("stack").expect("#[task] requires `stack = <expr>`");
    let arg = get("arg");
    let on = get("on").map(|v| placement_expr(&v)).unwrap_or_else(|| "thyra_kernel::task::Placement::Any".into());

    let (fn_name, has_params) = parse_fn(&item);
    let display_name = get("name")
        .map(|v| v.trim().to_string())
        .unwrap_or_else(|| format!("\"{fn_name}\""));

    let spawn_call = if has_params {
        format!(
            "SLOT.spawn_arg({display_name}, {prio}, {fn_name}, {arg})",
            arg = arg.as_deref().unwrap_or("0")
        )
    } else {
        assert!(arg.is_none(), "#[task] `arg` given but `{fn_name}` takes no parameter");
        format!("SLOT.spawn({display_name}, {prio}, {fn_name})")
    };

    let generated = format!(
        r#"
const _: () = {{
    static SLOT: thyra_kernel::task::Task<{{ {stack} }}> = thyra_kernel::task::Task::new();
    fn spawn_hook(core: thyra_kernel::task::CoreId, cluster: thyra_kernel::task::ClusterId) {{
        let on: thyra_kernel::task::Placement = {on};
        if on.matches(core, cluster) {{
            {spawn_call}.expect(concat!("spawn ", {display_name}));
        }}
    }}
    #[link_section = ".thyra_tasks"]
    #[used]
    static REGISTRATION: fn(thyra_kernel::task::CoreId, thyra_kernel::task::ClusterId) = spawn_hook;
}};
"#
    );

    let mut out = item;
    out.extend(generated.parse::<TokenStream>().expect("generated code parses"));
    out
}

/// Parse `key = tokens, key = tokens, ...` (value runs to the next
/// top-level comma, so expressions with commas inside parens are fine).
fn parse_args(attr: TokenStream) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut iter = attr.into_iter();
    loop {
        let key = match iter.next() {
            None => break,
            Some(TokenTree::Ident(i)) => i.to_string(),
            Some(t) => panic!("#[task] expected `key = value`, found `{t}`"),
        };
        match iter.next() {
            Some(TokenTree::Punct(p)) if p.as_char() == '=' => {}
            _ => panic!("#[task] expected `=` after `{key}`"),
        }
        let mut value = String::new();
        for t in iter.by_ref() {
            if let TokenTree::Punct(p) = &t {
                if p.as_char() == ',' {
                    break;
                }
            }
            value.push_str(&t.to_string());
        }
        assert!(!value.is_empty(), "#[task] missing value for `{key}`");
        out.push((key, value));
    }
    out
}

/// Sugar for the `on =` value: `any`, `core(N)`, `cluster(N)`, else a raw
/// `Placement` expression.
fn placement_expr(v: &str) -> String {
    let flat: String = v.chars().filter(|c| !c.is_whitespace()).collect();
    if flat == "any" {
        return "thyra_kernel::task::Placement::Any".into();
    }
    for (prefix, variant, id) in [("core(", "Core", "CoreId"), ("cluster(", "Cluster", "ClusterId")] {
        if let Some(inner) = flat.strip_prefix(prefix).and_then(|r| r.strip_suffix(')')) {
            if inner.chars().all(|c| c.is_ascii_digit()) {
                return format!(
                    "thyra_kernel::task::Placement::{variant}(thyra_kernel::task::{id}({inner}))"
                );
            }
        }
    }
    format!("({v})")
}

/// Find the annotated function's name and whether it takes parameters.
fn parse_fn(item: &TokenStream) -> (String, bool) {
    let mut iter = item.clone().into_iter().peekable();
    while let Some(t) = iter.next() {
        if let TokenTree::Ident(i) = &t {
            if i.to_string() == "fn" {
                let name = match iter.next() {
                    Some(TokenTree::Ident(n)) => n.to_string(),
                    _ => panic!("#[task] expected a function name after `fn`"),
                };
                let params = match iter.next() {
                    Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis => g,
                    _ => panic!("#[task] expected a parameter list on `{name}`"),
                };
                return (name, !params.stream().is_empty());
            }
        }
    }
    panic!("#[task] must be applied to a function");
}
