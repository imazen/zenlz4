//! Public-API surface snapshots for the parent `zenlz4` crate (`docs/public-api/`).
#[test]
fn public_api_surface_docs_are_current() {
    zenutils_apidoc::ApiDoc::new().workspace_dir("..").run();
}
