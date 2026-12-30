fn main() {
    // cargo run 和直接调用 shenctl 的 PATH 不同，PyO3 可能触发等价重链接。
    // 避免 PE 时间戳和随机调试标识使同一 Bot 被误判为另一组产物。
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=shenbot=/Brepro");
    }
}
