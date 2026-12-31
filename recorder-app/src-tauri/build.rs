fn main() {
    // 前端资源（../src）改动时也要重新嵌入，否则内嵌资源会停留在旧版本
    println!("cargo:rerun-if-changed=../src");
    // sherpa-onnx 原生库（sherpa-onnx-c-api.lib 导入库 + 同目录 DLL）
    println!("cargo:rerun-if-changed=native");
    let native = std::path::Path::new("native");
    if native.exists() {
        println!("cargo:rustc-link-search=native={}", native.display());
    }
    tauri_build::build()
}
