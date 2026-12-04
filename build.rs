use std::collections::HashMap;
use std::path::PathBuf;

fn main() {
    let material = PathBuf::from("ui/vendor/material-1.1.0/material.slint");
    let config = slint_build::CompilerConfiguration::new()
        .with_library_paths(HashMap::from([("material".into(), material)]))
        .with_style("fluent".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", config).expect("compile the desktop UI");
}
