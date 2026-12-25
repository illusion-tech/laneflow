//! 用原生程序推进核对负载，向标准输出写一份 JSON。浏览器的结果与它比较。

use std::error::Error;

use laneflow_web_demo::{CorridorDemo, VERIFY_SEEDS, VERIFY_TICKS, VERIFY_VEHICLES};

fn main() -> Result<(), Box<dyn Error>> {
    let mut digests = Vec::with_capacity(VERIFY_SEEDS.len());
    for seed in VERIFY_SEEDS {
        let mut demo = CorridorDemo::new(VERIFY_VEHICLES, u64::from(seed))?;
        demo.advance(VERIFY_TICKS)?;
        digests.push(format!(
            "    {{ \"seed\": {seed}, \"digest\": \"{}\" }}",
            demo.trajectory_digest()
        ));
    }
    println!(
        "{{\n  \"vehicles\": {VERIFY_VEHICLES},\n  \"ticks\": {VERIFY_TICKS},\n  \"runs\": [\n{}\n  ]\n}}",
        digests.join(",\n")
    );
    Ok(())
}
