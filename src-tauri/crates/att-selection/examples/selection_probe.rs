//! 排查前台应用是否提供选区，仅打印接口、决策、字数和耗时。不访问剪贴板或发键。
//! 用法：cargo run -p att-selection --example selection_probe -- [等待秒数]
fn main() {
    let seconds = std::env::args().nth(1).and_then(|value| value.parse().ok()).unwrap_or(3.0);
    std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    let started = std::time::Instant::now();
    let probe = att_selection::probe(att_selection::pointer::position());
    let app = att_selection::foreground_app().map(|a| a.name);
    println!(
        "应用 {app:?}，耗时 {}ms，类型 {:?}，接口 {:?}，允许复制方式 {:?}",
        started.elapsed().as_millis(),
        probe.hint,
        probe.method,
        probe.copy
    );
    match probe.reading {
        att_selection::Reading::Selected { text, area, .. } => {
            println!("选中 {} 字，是否提供坐标 {}", text.chars().count(), area.is_some())
        }
        other => println!("{other:?}"),
    }
}
