//! sigmaos-m4 — m4(1)-compatible CLI.

use sigmaos_m4::{read_all_input, write_output, Processor};
use std::env;
use std::io::{self, BufWriter};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "m4 [OPTIONS] [FILE...]
Macro processor.

Options:
  -I DIR       add DIR to include search path (repeatable)
  -d NAME      define NAME as empty (repeatable)
  -D NAME=VAL  define macro NAME to VAL
  -P           no path for includes (implies -I.)
  -s           silent on missing includes
  -h, --help   show this help
  -V, --version show version
";

fn main() -> ExitCode {
    let mut p = Processor::new();
    let mut files = Vec::new();
    let mut args = env::args().skip(1).peekable();
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("m4 0.1.0 (SigmaOS)");
                return ExitCode::SUCCESS;
            }
            "-I" => {
                if let Some(d) = args.next() {
                    p.include_path.push(PathBuf::from(d));
                }
            }
            "-d" => {
                if let Some(n) = args.next() {
                    p.define(&n, "");
                }
            }
            "-D" => {
                if let Some(nv) = args.next() {
                    if let Some(eq) = nv.find('=') {
                        p.define(&nv[..eq], &nv[eq + 1..]);
                    } else {
                        p.define(&nv, "1");
                    }
                }
            }
            "-P" => {
                p.include_path.clear();
            }
            "-s" => {}
            _ if a.starts_with("-I") => p.include_path.push(PathBuf::from(&a[2..])),
            _ if a.starts_with("-d") => p.define(&a[2..], ""),
            _ if a.starts_with("-D") => {
                let nv = &a[2..];
                if let Some(eq) = nv.find('=') {
                    p.define(&nv[..eq], &nv[eq + 1..]);
                } else {
                    p.define(nv, "1");
                }
            }
            _ if a.starts_with('-') => {
                eprintln!("m4: invalid option: {a}");
                return ExitCode::from(1);
            }
            _ => files.push(a),
        }
    }
    // GNU m4 also reads stdin after files.
    let mut input = String::new();
    for f in &files {
        match std::fs::read_to_string(f) {
            Ok(d) => input.push_str(&d),
            Err(e) => {
                eprintln!("m4: {f}: {e}");
                return ExitCode::from(1);
            }
        }
    }
    match read_all_input() {
        Ok(stdin_data) => input.push_str(&stdin_data),
        Err(_) => {}
    }
    if let Err(e) = p.run(&input) {
        eprintln!("m4: {e}");
        return ExitCode::from(1);
    }
    let stdout = io::stdout();
    let mut w = BufWriter::new(stdout.lock());
    let _ = write_output(&mut w, &p);
    ExitCode::SUCCESS
}
