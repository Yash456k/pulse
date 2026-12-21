fn main() {
    // Generate the compressed assets once, before Cargo compiles either the
    // application or its tests. Parallel macro expansion can otherwise read
    // the same cache entry while another compiler is still writing it.
    let attributes = tauri_build::Attributes::new().codegen(tauri_build::CodegenContext::new());
    tauri_build::try_build(attributes).expect("failed to generate the Pulse application context");
}
