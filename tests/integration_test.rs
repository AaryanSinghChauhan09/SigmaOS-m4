use sigmaos_m4::Processor;

fn run(input: &str) -> String {
    let mut p = Processor::new();
    p.run(input).unwrap();
    p.out
}

#[test]
fn define_and_expand() {
    assert_eq!(run("define(`foo', `bar')foo"), "bar");
}

#[test]
fn args_substitution() {
    assert_eq!(run("define(`swap', `$2$1')swap(`a',`b')"), "ba");
}

#[test]
fn nested_expansion() {
    assert_eq!(run("define(`a',`b')define(`b',`c')a"), "c");
}

#[test]
fn ifdef_and_ifelse() {
    assert_eq!(run("ifdef(`x', `yes', `no')"), "no");
    assert_eq!(run("define(`x',`1')ifdef(`x', `yes', `no')"), "yes");
    assert_eq!(run("ifelse(, `empty-true', `x', `no')"), "no"); // empty first arg is false in GNU m4
    assert_eq!(run("ifelse(`', `1', `', `2', `dflt')"), "dflt");
}

#[test]
fn quoting_protects() {
    // `foo' quoted → not expanded
    assert_eq!(run("define(`foo',`BAR')`foo'"), "foo");
}

#[test]
fn format_builtin() {
    assert_eq!(run("format(`%s-%d', `hi', `42')"), "hi-42");
}

#[test]
fn index_translit_len_substr() {
    assert_eq!(run("index(`hello', `ll')"), "2");
    assert_eq!(run("index(`hello', `z')"), "-1");
    assert_eq!(run("translit(`abc', `abc', `xyz')"), "xyz");
    assert_eq!(run("len(`hello')"), "5");
    assert_eq!(run("substr(`hello', `1', `3')"), "ell");
}

#[test]
fn incr_decr_eval() {
    assert_eq!(run("incr(`41')"), "42");
    assert_eq!(run("decr(`42')"), "41");
    assert_eq!(run("eval(`20+22')"), "42");
}

#[test]
fn comments_stripped() {
    assert_eq!(run("hello # comment\nworld"), "hello \nworld");
}

#[test]
fn syscmd_and_sysval() {
    let out = run("syscmd(`echo hi')");
    assert!(out.contains("hi"));
}

#[test]
fn changequote() {
    assert_eq!(run("changequote({,})define({x}, {y})x"), "y");
}

#[test]
fn errprint_and_exit() {
    let out = run("errprint(`oops')m4exit()after");
    assert_eq!(out, ""); // exit stops processing
}
