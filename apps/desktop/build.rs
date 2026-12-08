fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=windows/app.rc");
        println!("cargo:rerun-if-changed=windows/magic-mute.ico");
        embed_resource::compile("windows/app.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the Magic Mute icon");
    }
}
