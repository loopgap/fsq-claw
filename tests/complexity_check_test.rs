//! 复杂度检查脚本测试
//!
//! 这个文件包含用于验证复杂度检查脚本的测试用例
//! 注意：这些代码故意包含高复杂度模式，仅用于测试目的

#[cfg(test)]
mod complexity_tests {
    /// 测试嵌套循环检测
    /// 故意的 O(n²) 复杂度
    #[allow(dead_code)]
    fn nested_loop_example() {
        let data = [1, 2, 3, 4, 5];

        // 外层循环
        for i in &data {
            // 内层循环 - O(n²)
            for j in &data {
                println!("{} {}", i, j);
            }
        }
    }

    /// 测试无限制 collect 检测
    /// 故意的无限制分配
    #[allow(dead_code)]
    fn unbounded_collect_example() {
        let data: Vec<i32> = (1..=5).collect();

        // 无限制的 collect
        let _result: Vec<&i32> = data.iter().collect::<Vec<_>>();
    }

    /// 测试阻塞操作检测
    /// 故意的阻塞操作
    #[allow(dead_code)]
    fn blocking_operation_example() {
        // 阻塞操作
        std::thread::sleep(std::time::Duration::from_secs(1));
    }

    /// 测试正确的实现（应该通过检查）
    #[allow(dead_code)]
    fn correct_implementation() {
        let data = [1, 2, 3, 4, 5];

        // 使用 take 限制
        let _result: Vec<&i32> = data.iter().take(3).collect();

        // 使用 tokio 异步 sleep
        // tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}
