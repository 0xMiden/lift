fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The standalone relayer submits the sealed payload using the published RPC schema.
    println!("cargo::rerun-if-changed=build.rs");
    let mut config = tonic_prost_build::Config::new();
    for (proto, rust) in miden_objects::EXTERN_PATHS {
        config.extern_path(*proto, *rust);
    }
    config.include_file("settlement_rpc.rs");
    tonic_prost_build::configure()
        .build_server(false)
        .compile_fds_with_config(miden_node_proto_build::rpc_api_descriptor(), config)?;
    Ok(())
}
