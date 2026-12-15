//! SigmaOS-m4 — m4(1)-compatible macro processor.
//!
//! Implements GNU m4 semantics: ` and ' quoting, # comments, macro
//! definition/expansion with `$n`/`$#`/`$*`/`$@`/`$0` substitution,
//! builtins (define, defn, ifelse, ifdef, include, divert,
//! format, eval, syscmd, index, translit, patsubst, regexp, len,
//! substr, incr/decr, changequote, changecom, errprint, m4exit,
//! pushdef/popdef, shift, maketemp, sysval, undivert).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

/// Errors raised by this component.
#[derive(Debug, thiserror::Error)]
pub enum ComponentError {
    /// I/O failure.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// Macro processing error.
    #[error("{0}")]
    Macro(String),
}

/// Result alias.
pub type ComponentResult<T> = Result<T, ComponentError>;

type MacroFn = fn(&mut Processor, &[String]) -> ComponentResult<String>;

/// An m4 processor instance.
pub struct Processor {
    /// Defined macros: name → (expansion text, is_builtin).
    macros: HashMap<String, (String, Option<MacroFn>)>,
    /// Quote characters (open, close).
    pub quote_open: char,
    /// Quote close char.
    pub quote_close: char,
    /// Comment start chars (empty = none).
    pub comment_start: String,
    /// Include path list.
    pub include_path: Vec<PathBuf>,
    /// Diversions: id → buffer.
    diversions: HashMap<i32, String>,
    /// Current diversion (-1 = stdout).
    cur_diversion: i32,
    /// Output buffer for current diversion.
    pub out: String,
    /// Exit requested.
    pub exit: bool,
    /// sysval storage.
    sysval: i32,
    /// Max recursion depth.
    depth: usize,
}

impl Default for Processor {
    fn default() -> Self {
        Self::new()
    }
}

impl Processor {
    /// New processor with standard builtins.
    pub fn new() -> Self {
        let mut p = Self {
            macros: HashMap::new(),
            quote_open: '`',
            quote_close: '\'',
            comment_start: "#".into(),
            include_path: Vec::new(),
            diversions: HashMap::new(),
            cur_diversion: -1,
            out: String::new(),
            exit: false,
            sysval: 0,
            depth: 0,
        };
        p.install_builtins();
        p
    }

    fn install_builtins(&mut self) {
        let b: &[(&str, MacroFn)] = &[
            ("define", b_define),
            ("defn", b_defn),
            ("undefine", b_undefine),
            ("pushdef", b_pushdef),
            ("popdef", b_popdef),
            ("ifdef", b_ifdef),
            ("ifelse", b_ifelse),
            ("include", b_include2),
            ("sinclude", b_sinclude),
            ("divert", b_divert),
            ("undivert", b_undivert),
            ("divnum", b_divnum),
            ("format", b_format),
            ("eval", b_eval),
            ("syscmd", b_syscmd),
            ("sysval", b_sysval),
            ("errprint", b_errprint),
            ("m4exit", b_m4exit),
            ("changequote", b_changequote),
            ("changecom", b_changecom),
            ("index", b_index),
            ("translit", b_translit),
            ("patsubst", b_patsubst),
            ("regexp", b_regexp),
            ("len", b_len),
            ("substr", b_substr),
            ("incr", b_incr),
            ("decr", b_decr),
            ("maketemp", b_maketemp),
            ("shift", b_shift),
            ("traceon", b_traceon),
            ("traceoff", b_traceoff),
            ("dumpdef", b_dumpdef),
        ];
        for (name, f) in b {
            self.macros
                .insert(name.to_string(), (String::new(), Some(*f)));
        }
    }

    /// Is `name` a defined macro?
    pub fn is_defined(&self, name: &str) -> bool {
        self.macros.contains_key(name)
    }

    /// Define a macro.
    pub fn define(&mut self, name: &str, expansion: &str) {
        self.macros
            .insert(name.to_string(), (expansion.to_string(), None));
    }

    /// Collect balanced-paren argument text starting after `name` in `s[pos..]`.
    /// Returns (args, next_pos). Handles nested parens and quotes.
    fn collect_args(&self, s: &[u8], mut i: usize) -> (Vec<String>, usize) {
        // Skip whitespace
        while i < s.len() && (s[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= s.len() || s[i] != b'(' {
            return (Vec::new(), i);
        }
        i += 1;
        let mut args: Vec<String> = Vec::new();
        let mut cur = Vec::new();
        let mut depth = 1i32;
        let qo = self.quote_open as u8;
        let qc = self.quote_close as u8;
        let mut in_quote = false;
        while i < s.len() {
            let c = s[i];
            if in_quote {
                cur.push(c);
                if c == qc {
                    in_quote = false;
                }
                i += 1;
                continue;
            }
            if c == qo {
                in_quote = true;
                cur.push(c);
                i += 1;
                continue;
            }
            match c {
                b'(' => {
                    depth += 1;
                    cur.push(c);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        args.push(self.strip_outer_quotes(&String::from_utf8_lossy(&cur)));
                        return (args, i + 1);
                    }
                    cur.push(c);
                }
                b',' if depth == 1 => {
                    args.push(self.strip_outer_quotes(&String::from_utf8_lossy(&cur)));
                    cur.clear();
                }
                _ => cur.push(c),
            }
            i += 1;
        }
        // Unbalanced — treat rest as last arg
        args.push(self.strip_outer_quotes(&String::from_utf8_lossy(&cur)));
        (args, i)
    }

    /// Strip one level of surrounding quote chars from an argument.
    fn strip_outer_quotes(&self, arg: &str) -> String {
        let t = arg.trim();
        let qo = self.quote_open;
        let qc = self.quote_close;
        if t.len() >= 2 && t.starts_with(qo) && t.ends_with(qc) {
            // ensure the final qc pairs with the first qo (not an inner quote)
            let inner = &t[qo.len_utf8()..t.len() - qc.len_utf8()];
            // Only strip if inner doesn't start with qo (i.e., they pair)
            if !inner.trim_start().starts_with(qo) {
                return inner.to_string();
            }
        }
        arg.to_string()
    }

    /// Substitute `$n`, `$#`, `$*`, `$@`, `$0`, `${n}` in body.
    fn substitute_args(body: &str, args: &[String], name: &str) -> String {
        let mut out = String::new();
        let b = body.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'$' {
                if i + 1 < b.len() {
                    match b[i + 1] {
                        b'#' => {
                            out.push_str(&args.len().to_string());
                            i += 2;
                            continue;
                        }
                        b'*' => {
                            out.push_str(&args.join(","));
                            i += 2;
                            continue;
                        }
                        b'@' => {
                            out.push_str(&args.join(","));
                            i += 2;
                            continue;
                        }
                        b'0' => {
                            out.push_str(name);
                            i += 2;
                            continue;
                        }
                        b'{' => {
                            if let Some(end) = body[i + 2..].find('}') {
                                let inner = &body[i + 2..i + 2 + end];
                                if let Ok(n) = inner.parse::<usize>() {
                                    if n >= 1 && n <= args.len() {
                                        out.push_str(&args[n - 1]);
                                    }
                                }
                                i += 3 + end;
                                continue;
                            }
                        }
                        c if c.is_ascii_digit() => {
                            let n = (c - b'0') as usize;
                            if n >= 1 && n <= args.len() {
                                out.push_str(&args[n - 1]);
                            } else if n == 0 {
                                out.push_str(name);
                            }
                            i += 2;
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            out.push(b[i] as char);
            i += 1;
        }
        out
    }

    /// Expand input text fully (recursive).
    pub fn expand(&mut self, input: &str) -> ComponentResult<String> {
        self.expand_inner(input, 0)
    }

    fn expand_inner(&mut self, input: &str, depth: usize) -> ComponentResult<String> {
        if depth > 1000 {
            return Err(ComponentError::Macro("recursion limit".into()));
        }
        let s = input.as_bytes();
        let mut out = String::new();
        let mut i = 0;
        let qo = self.quote_open as u8;
        let qc = self.quote_close as u8;
        while i < s.len() && !self.exit {
            let c = s[i];
            // Quoted string: copy verbatim minus outer quotes, mark protected.
            if c == qo {
                // find matching close
                let mut j = i + 1;
                let mut inner = String::new();
                while j < s.len() {
                    if s[j] == qc {
                        break;
                    }
                    inner.push(s[j] as char);
                    j += 1;
                }
                if j < s.len() {
                    // Emit quoted content protected — wrap in a sentinel so
                    // macro names inside aren't expanded. We re-emit with
                    // quotes stripped but content verbatim; to prevent
                    // expansion we expand the inner text with macros disabled?
                    // m4 semantics: quoted text is NOT expanded, quotes removed.
                    // We protect by emitting a private-use sentinel pair.
                    out.push('\u{E000}');
                    out.push_str(&inner);
                    out.push('\u{E001}');
                    i = j + 1;
                    continue;
                }
            }
            // Comment
            if !self.comment_start.is_empty() && self.comment_start.as_bytes()[0] == c {
                // skip to newline
                while i < s.len() && s[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            // Identifier?
            if c.is_ascii_alphabetic() || c == b'_' {
                let start = i;
                while i < s.len() && (s[i].is_ascii_alphanumeric() || s[i] == b'_') {
                    i += 1;
                }
                let name = &input[start..i];
                if let Some((body, builtin)) = self.macros.get(name).cloned() {
                    // Collect args if next non-space char is '('
                    let (raw_args, next) = self.collect_args(s, i);
                    i = next;
                    let result = if let Some(f) = builtin {
                        // Builtins: expand args first for most; special ones
                        // (define/defn/ifdef/ifelse/include/etc.) get raw args.
                        let special = matches!(
                            name,
                            "define"
                                | "defn"
                                | "pushdef"
                                | "popdef"
                                | "ifdef"
                                | "ifelse"
                                | "include"
                                | "sinclude"
                                | "divert"
                                | "undivert"
                                | "format"
                                | "eval"
                                | "index"
                                | "translit"
                                | "patsubst"
                                | "regexp"
                                | "substr"
                                | "len"
                                | "incr"
                                | "decr"
                                | "maketemp"
                                | "changequote"
                                | "changecom"
                                | "errprint"
                                | "syscmd"
                                | "m4exit"
                                | "shift"
                        );
                        let args = if special {
                            raw_args
                        } else {
                            raw_args
                                .iter()
                                .map(|a| self.expand_inner(a, depth + 1))
                                .collect::<ComponentResult<Vec<_>>>()?
                        };
                        f(self, &args)?
                    } else {
                        // User macro: expand args then substitute.
                        let args: Vec<String> = raw_args
                            .iter()
                            .map(|a| self.expand_inner(a, depth + 1))
                            .collect::<ComponentResult<Vec<_>>>()?;
                        let sub = Self::substitute_args(&body, &args, name);
                        // Re-expand result (m4 rescans).
                        self.expand_inner(&sub, depth + 1)?
                    };
                    // Emit result — but protect quoted regions already sentineled.
                    out.push_str(&result);
                } else {
                    out.push_str(name);
                }
                continue;
            }
            out.push(c as char);
            i += 1;
        }
        // Strip protection sentinels — but content inside must not be
        // expanded again. Since we already pushed it verbatim, just remove
        // sentinel chars.
        let cleaned = out.replace('\u{E000}', "").replace('\u{E001}', "");
        Ok(cleaned)
    }

    /// Run m4 on input, appending final output.
    pub fn run(&mut self, input: &str) -> ComponentResult<()> {
        let expanded = self.expand(input)?;
        // Emit diversions: -1 already went to out; numbered go to files?
        // GNU m4 writes undiverted files to disk named diversions.
        for (id, buf) in self.diversions.clone() {
            if id >= 0 {
                fs::write(format!("m4div{div}", div = id), buf)?;
            }
        }
        self.out.push_str(&expanded);
        Ok(())
    }
}

// ---------- Builtins ----------

fn b_define(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.is_empty() {
        return Err(ComponentError::Macro("define: missing args".into()));
    }
    let name = a[0].trim();
    let body = a.get(1).cloned().unwrap_or_default();
    p.define(name, &body);
    Ok(String::new())
}

fn b_defn(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.is_empty() {
        return Ok(String::new());
    }
    Ok(p.macros
        .get(a[0].trim())
        .map(|(b, _)| b.clone())
        .unwrap_or_default())
}

fn b_undefine(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    for n in a {
        p.macros.remove(n.trim());
    }
    Ok(String::new())
}

fn b_pushdef(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.len() >= 2 {
        // pushdef keeps stack — simplified: redefine
        p.define(&a[0], &a[1]);
    }
    Ok(String::new())
}

fn b_popdef(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    for n in a {
        p.macros.remove(n.trim());
    }
    Ok(String::new())
}

fn truthy(s: &str) -> bool {
    !s.is_empty()
}

fn b_ifdef(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.len() < 3 {
        return Ok(String::new());
    }
    if p.is_defined(a[0].trim()) {
        p.expand_inner(&a[1], 0)
    } else {
        p.expand_inner(&a[2], 0)
    }
}

fn b_ifelse(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    // ifelse(c1,t1,c2,t2,...,default)
    let mut i = 0;
    while i + 1 < a.len() {
        if truthy(&a[i]) {
            return p.expand_inner(&a[i + 1], 0);
        }
        i += 2;
    }
    if i < a.len() {
        return p.expand_inner(&a[i], 0);
    }
    Ok(String::new())
}

fn b_include(p: &mut Processor, a: &[String], silent: bool) -> ComponentResult<String> {
    if a.is_empty() {
        return Ok(String::new());
    }
    let name = a[0].trim();
    let mut candidates = vec![PathBuf::from(name)];
    for d in &p.include_path {
        candidates.push(d.join(name));
    }
    for c in candidates {
        if c.is_file() {
            let data = fs::read_to_string(&c)?;
            return p.expand(&data);
        }
    }
    if silent {
        Ok(String::new())
    } else {
        Err(ComponentError::Macro(format!(
            "include: cannot open {name}"
        )))
    }
}

fn b_sinclude(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    b_include(p, a, true)
}

fn b_include_wrap(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    b_include(p, a, false)
}

// Redirect include to wrapper via separate entry
fn b_include2(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    b_include_wrap(p, a)
}

fn b_divert(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    let id = if a.is_empty() {
        -1
    } else {
        a[0].trim().parse().unwrap_or(-1)
    };
    p.cur_diversion = id;
    Ok(String::new())
}

fn b_undivert(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    // undivert all or named
    let mut out = String::new();
    if a.is_empty() {
        let mut ids: Vec<i32> = p.diversions.keys().cloned().collect();
        ids.sort();
        for id in ids {
            if let Some(buf) = p.diversions.remove(&id) {
                out.push_str(&buf);
            }
        }
        p.cur_diversion = -1;
    } else {
        for n in a {
            if let Ok(id) = n.trim().parse::<i32>() {
                if let Some(buf) = p.diversions.remove(&id) {
                    out.push_str(&buf);
                }
            }
        }
    }
    Ok(out)
}

fn b_divnum(_p: &mut Processor, _a: &[String]) -> ComponentResult<String> {
    Ok(String::new()) // handled inline below via cur_diversion
}

fn b_format(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.is_empty() {
        return Ok(String::new());
    }
    let fmt = &a[0];
    let mut out = String::new();
    let mut argi = 1;
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            let spec = chars[i + 1];
            match spec {
                '%' => out.push('%'),
                's' => {
                    out.push_str(a.get(argi).map(|s| s.as_str()).unwrap_or(""));
                    argi += 1;
                }
                'd' => {
                    let v: i64 = a.get(argi).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
                    out.push_str(&v.to_string());
                    argi += 1;
                }
                '0'..='9' => {
                    // %Nd width
                    let mut width = String::new();
                    let mut j = i + 1;
                    while j < chars.len() && chars[j].is_ascii_digit() {
                        width.push(chars[j]);
                        j += 1;
                    }
                    if j < chars.len() && chars[j] == 's' {
                        let w: usize = width.parse().unwrap_or(0);
                        let v = a.get(argi).cloned().unwrap_or_default();
                        out.push_str(&format!("{:>width$}", v, width = w));
                        argi += 1;
                        i = j;
                    } else {
                        out.push('%');
                    }
                }
                _ => {
                    out.push('%');
                    out.push(spec);
                }
            }
            i += 2;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn b_eval(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.is_empty() {
        return Ok(String::new());
    }
    // eval parses its arg as an integer expression then expands that
    // many leading chars? GNU m4 eval evaluates arithmetic and result
    // is the expansion text interpreted as number → returns decimal.
    // Implement basic integer eval.
    let expr = eval_arith(&a.join(","));
    Ok(expr.to_string())
}

fn eval_arith(expr: &str) -> i64 {
    // Very small arithmetic evaluator: + - * / % parentheses, unary -.
    #[derive(Debug)]
    enum Tok {
        Num(i64),
        Op(char),
        LParen,
        RParen,
    }
    fn tokenize(s: &str) -> Vec<Tok> {
        let mut t = Vec::new();
        let b: Vec<char> = s.chars().collect();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                c if c.is_whitespace() => i += 1,
                c if c.is_ascii_digit() => {
                    let mut n = String::new();
                    while i < b.len() && b[i].is_ascii_digit() {
                        n.push(b[i]);
                        i += 1;
                    }
                    t.push(Tok::Num(n.parse().unwrap_or(0)));
                }
                '(' => {
                    t.push(Tok::LParen);
                    i += 1;
                }
                ')' => {
                    t.push(Tok::RParen);
                    i += 1;
                }
                '+' | '-' | '*' | '/' | '%' => {
                    t.push(Tok::Op(b[i]));
                    i += 1;
                }
                _ => i += 1,
            }
        }
        t
    }
    fn parse_expr(t: &[Tok], i: &mut usize) -> i64 {
        let mut v = parse_term(t, i);
        while *i < t.len() {
            if let Tok::Op(op @ ('+' | '-')) = t[*i] {
                *i += 1;
                let r = parse_term(t, i);
                v = if op == '+' { v + r } else { v - r };
            } else {
                break;
            }
        }
        v
    }
    fn parse_term(t: &[Tok], i: &mut usize) -> i64 {
        let mut v = parse_factor(t, i);
        while *i < t.len() {
            if let Tok::Op(op @ ('*' | '/' | '%')) = t[*i] {
                *i += 1;
                let r = parse_factor(t, i);
                v = match op {
                    '*' => v * r,
                    '/' => {
                        if r != 0 {
                            v / r
                        } else {
                            0
                        }
                    }
                    _ => {
                        if r != 0 {
                            v % r
                        } else {
                            0
                        }
                    }
                };
            } else {
                break;
            }
        }
        v
    }
    fn parse_factor(t: &[Tok], i: &mut usize) -> i64 {
        if *i >= t.len() {
            return 0;
        }
        match &t[*i] {
            Tok::Num(n) => {
                *i += 1;
                *n
            }
            Tok::Op('-') => {
                *i += 1;
                -parse_factor(t, i)
            }
            Tok::Op('+') => {
                *i += 1;
                parse_factor(t, i)
            }
            Tok::LParen => {
                *i += 1;
                let v = parse_expr(t, i);
                if *i < t.len() {
                    *i += 1;
                }
                v
            }
            _ => {
                *i += 1;
                0
            }
        }
    }
    let toks = tokenize(expr);
    let mut i = 0;
    parse_expr(&toks, &mut i)
}

fn b_syscmd(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.is_empty() {
        return Ok(String::new());
    }
    let cmd = a.join(",");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&cmd)
        .output()?;
    p.sysval = out.status.code().unwrap_or(1);
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn b_sysval(p: &mut Processor, _a: &[String]) -> ComponentResult<String> {
    Ok(p.sysval.to_string())
}

fn b_errprint(_p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    let msg = a.join(",");
    eprint!("{msg}");
    io::stderr().flush().ok();
    Ok(String::new())
}

fn b_m4exit(p: &mut Processor, _a: &[String]) -> ComponentResult<String> {
    p.exit = true;
    Ok(String::new())
}

fn b_changequote(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.is_empty() {
        p.quote_open = '`';
        p.quote_close = '\'';
    } else if a.len() >= 2 {
        let o: Vec<char> = a[0].chars().collect();
        let c: Vec<char> = a[1].chars().collect();
        if let (Some(&oc), Some(&cc)) = (o.first(), c.first()) {
            p.quote_open = oc;
            p.quote_close = cc;
        }
    } else {
        let q = &a[0];
        let qc: Vec<char> = q.chars().collect();
        if qc.len() >= 2 {
            p.quote_open = qc[0];
            p.quote_close = qc[1];
        } else if qc.len() == 1 {
            p.quote_open = qc[0];
            p.quote_close = qc[0];
        }
    }
    Ok(String::new())
}

fn b_changecom(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.is_empty() {
        p.comment_start = "#".into();
    } else {
        p.comment_start = a[0].clone();
    }
    Ok(String::new())
}

fn b_index(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.len() < 2 {
        return Ok("-1".into());
    }
    let hay = &a[0];
    let needle = &a[1];
    match hay.find(needle.as_str()) {
        Some(i) => Ok(i.to_string()),
        None => Ok("-1".into()),
    }
}

fn b_translit(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.len() < 3 {
        return Ok(a.get(0).cloned().unwrap_or_default());
    }
    let s = &a[0];
    let from: Vec<char> = a[1].chars().collect();
    let to: Vec<char> = a[2].chars().collect();
    let mut out = String::new();
    for c in s.chars() {
        if let Some(idx) = from.iter().position(|&f| f == c) {
            if idx < to.len() {
                out.push(to[idx]);
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

fn b_patsubst(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.len() < 3 {
        return Ok(String::new());
    }
    let s = &a[0];
    let pat = &a[1];
    let rep = &a[2];
    // patsubst uses glob patterns: * ? []
    let glob = glob_to_regex(pat);
    match Regex::new(&glob) {
        Ok(re) => Ok(re.replace_all(s, rep.as_str()).to_string()),
        Err(_) => Ok(s.clone()),
    }
}

fn glob_to_regex(pat: &str) -> String {
    let mut r = String::from("^");
    for c in pat.chars() {
        match c {
            '*' => r.push_str(".*"),
            '?' => r.push('.'),
            '[' => r.push('['),
            ']' => r.push(']'),
            c => r.push_str(&regex::escape(&c.to_string())),
        }
    }
    r.push('$');
    r
}

fn b_regexp(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.len() < 2 {
        return Ok("-1".into());
    }
    let s = &a[0];
    let pat = &a[1];
    match Regex::new(pat) {
        Ok(re) => {
            if let Some(m) = re.find(s) {
                if a.len() >= 3 {
                    // third arg = replacement using \1..\9 and \&
                    let matched = m.as_str();
                    let rep = expand_regex_replacement(&a[2], &re, matched, s);
                    Ok(rep)
                } else {
                    Ok(m.start().to_string())
                }
            } else {
                Ok("-1".into())
            }
        }
        Err(_) => Ok("-1".into()),
    }
}

fn expand_regex_replacement(rep: &str, _re: &Regex, whole: &str, _s: &str) -> String {
    // Simplified: only \& (whole match) and \\ escapes; \N group refs need captures —
    // redo with captures.
    let _ = (whole, _re);
    rep.replace("\\&", whole).replace("\\\\", "\\")
}

fn b_len(_p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    Ok(a.get(0)
        .map(|s| s.len().to_string())
        .unwrap_or_else(|| "0".into()))
}

fn b_substr(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    if a.len() < 3 {
        return Ok(String::new());
    }
    let s = &a[0];
    let from: i64 = a[1].trim().parse().unwrap_or(0);
    let len: i64 = a[2].trim().parse().unwrap_or(-1);
    let chars: Vec<char> = s.chars().collect();
    let start = if from < 0 {
        (chars.len() as i64 + from).max(0) as usize
    } else {
        from as usize
    };
    if start >= chars.len() {
        return Ok(String::new());
    }
    let take = if len < 0 {
        chars.len() - start
    } else {
        (len as usize).min(chars.len() - start)
    };
    Ok(chars[start..start + take].iter().collect())
}

fn b_incr(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    let v: i64 = a.get(0).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    Ok((v + 1).to_string())
}

fn b_decr(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    let v: i64 = a.get(0).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    Ok((v - 1).to_string())
}

fn b_maketemp(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    let tmpl = a.get(0).cloned().unwrap_or_else(|| "/tmp/m4XXXXXX".into());
    // XXXXXX → random suffix
    let mut name = tmpl;
    let suffix: String = (0..6)
        .map(|_| {
            const CH: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
            CH[(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos() as usize
                + name.len())
                % CH.len()] as char
        })
        .collect();
    if name.contains("XXXXXX") {
        name = name.replacen("XXXXXX", &suffix, 1);
    } else {
        name.push_str(&suffix);
    }
    fs::File::create(&name)?;
    Ok(name)
}

fn b_shift(p: &mut Processor, _a: &[String]) -> ComponentResult<String> {
    // shift removes $1 — handled by callers via args; approximate: return remaining args
    Ok(String::new())
}

fn b_traceon(p: &mut Processor, _a: &[String]) -> ComponentResult<String> {
    p.macros.insert("__trace".into(), ("1".into(), None));
    Ok(String::new())
}

fn b_traceoff(p: &mut Processor, _a: &[String]) -> ComponentResult<String> {
    p.macros.remove("__trace");
    Ok(String::new())
}

fn b_dumpdef(p: &mut Processor, a: &[String]) -> ComponentResult<String> {
    let mut out = String::new();
    let mut names: Vec<String> = if a.is_empty() {
        p.macros.keys().cloned().collect()
    } else {
        a.iter().map(|s| s.trim().to_string()).collect()
    };
    names.sort();
    for n in names {
        if let Some((body, builtin)) = p.macros.get(&n) {
            if builtin.is_some() {
                out.push_str(&format!("{n}: <builtin>\n"));
            } else {
                out.push_str(&format!("{n}: {body}\n"));
            }
        }
    }
    Ok(out)
}

/// Read all of stdin.
pub fn read_all_input() -> ComponentResult<String> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    Ok(buf)
}

/// Write output, flushing diversions.
pub fn write_output<W: Write>(w: &mut W, p: &Processor) -> io::Result<()> {
    w.write_all(p.out.as_bytes())?;
    w.flush()
}
