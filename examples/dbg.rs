fn main() {
    let mut p = sigmaos_m4::Processor::new();
    let e = p.expand("define(`foo', `bar')defn(`foo')");
    println!("expand={:?}", e);
    let e2 = p.expand("defn(`foo')");
    println!("defn only={:?}", e2);
    let e3 = p.expand("foo");
    println!("foo={:?}", e3);
}
