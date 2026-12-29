//! 排查「某个应用读不到选区」用：倒数几秒后读一次前台应用的选区，只打印字数、开头几个字和坐标。
//! 用法：cargo run -p att-selection --example selection_probe -- [等待秒数]

fn main() {
    let seconds = std::env::args().nth(1).and_then(|value| value.parse().ok()).unwrap_or(3.0);
    std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    let started = std::time::Instant::now();
    let reading = att_selection::read(att_selection::pointer::position());
    let elapsed = started.elapsed().as_millis();
    println!("应用：{:?}", att_selection::foreground_app());
    match reading {
        att_selection::Reading::Selected { text, area, block } => {
            let head: String = text.chars().take(24).collect();
            let (chars, lines) = (text.chars().count(), text.lines().count());
            println!("选中 {chars} 字 {lines} 行（{elapsed}ms）：{head:?}\n位置 {area:?}\n整块 {block:?}");
        }
        other => println!("{other:?}（{elapsed}ms）"),
    }
}
