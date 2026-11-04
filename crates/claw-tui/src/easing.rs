//! 缓动函数库
//!
//! 提供多种缓动函数用于动画系统。
//! 参考: <https://easings.net/>

/// 缓动函数类型
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EasingType {
    /// 线性
    Linear,
    /// 缓入 (二次方)
    EaseInQuad,
    /// 缓出 (二次方)
    EaseOutQuad,
    /// 缓入缓出 (二次方)
    EaseInOutQuad,
    /// 缓入 (三次方)
    EaseInCubic,
    /// 缓出 (三次方)
    EaseOutCubic,
    /// 缓入缓出 (三次方)
    EaseInOutCubic,
    /// 缓入 (正弦)
    EaseInSine,
    /// 缓出 (正弦)
    EaseOutSine,
    /// 缓入缓出 (正弦)
    EaseInOutSine,
}

/// 缓动函数计算器
pub struct Easing;

impl Easing {
    /// 计算缓动值
    ///
    /// # Arguments
    /// * `easing` - 缓动类型
    /// * `t` - 进度值 (0.0 - 1.0)
    ///
    /// # Returns
    /// 缓动后的值 (0.0 - 1.0)
    #[must_use]
    pub fn calculate(easing: EasingType, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match easing {
            EasingType::Linear => Self::linear(t),
            EasingType::EaseInQuad => Self::ease_in_quad(t),
            EasingType::EaseOutQuad => Self::ease_out_quad(t),
            EasingType::EaseInOutQuad => Self::ease_in_out_quad(t),
            EasingType::EaseInCubic => Self::ease_in_cubic(t),
            EasingType::EaseOutCubic => Self::ease_out_cubic(t),
            EasingType::EaseInOutCubic => Self::ease_in_out_cubic(t),
            EasingType::EaseInSine => Self::ease_in_sine(t),
            EasingType::EaseOutSine => Self::ease_out_sine(t),
            EasingType::EaseInOutSine => Self::ease_in_out_sine(t),
        }
    }

    /// 线性缓动
    #[must_use]
    pub fn linear(t: f32) -> f32 {
        t
    }

    /// 缓入 (二次方)
    #[must_use]
    pub fn ease_in_quad(t: f32) -> f32 {
        t * t
    }

    /// 缓出 (二次方)
    #[must_use]
    pub fn ease_out_quad(t: f32) -> f32 {
        t * (2.0 - t)
    }

    /// 缓入缓出 (二次方)
    #[must_use]
    pub fn ease_in_out_quad(t: f32) -> f32 {
        if t < 0.5 {
            2.0 * t * t
        } else {
            -1.0 + (4.0 - 2.0 * t) * t
        }
    }

    /// 缓入 (三次方)
    #[must_use]
    pub fn ease_in_cubic(t: f32) -> f32 {
        t * t * t
    }

    /// 缓出 (三次方)
    #[must_use]
    pub fn ease_out_cubic(t: f32) -> f32 {
        let t = t - 1.0;
        t * t * t + 1.0
    }

    /// 缓入缓出 (三次方)
    #[must_use]
    pub fn ease_in_out_cubic(t: f32) -> f32 {
        if t < 0.5 {
            4.0 * t * t * t
        } else {
            let t = t * 2.0 - 2.0;
            f32::midpoint(t * t * t, 2.0)
        }
    }

    /// 缓入 (正弦)
    #[must_use]
    pub fn ease_in_sine(t: f32) -> f32 {
        1.0 - (t * std::f32::consts::FRAC_PI_2).cos()
    }

    /// 缓出 (正弦)
    #[must_use]
    pub fn ease_out_sine(t: f32) -> f32 {
        (t * std::f32::consts::FRAC_PI_2).sin()
    }

    /// 缓入缓出 (正弦)
    #[must_use]
    pub fn ease_in_out_sine(t: f32) -> f32 {
        -((std::f32::consts::PI * t).cos() - 1.0) / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPSILON: f32 = 0.001;

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() < EPSILON
    }

    #[test]
    fn test_boundary_values() {
        // 所有缓动函数在 0.0 和 1.0 处应该返回边界值
        let easings = [
            EasingType::Linear,
            EasingType::EaseInQuad,
            EasingType::EaseOutQuad,
            EasingType::EaseInOutQuad,
            EasingType::EaseInCubic,
            EasingType::EaseOutCubic,
            EasingType::EaseInOutCubic,
            EasingType::EaseInSine,
            EasingType::EaseOutSine,
            EasingType::EaseInOutSine,
        ];

        for easing in &easings {
            assert!(
                approx_eq(Easing::calculate(*easing, 0.0), 0.0),
                "{:?} at 0.0",
                easing
            );
            assert!(
                approx_eq(Easing::calculate(*easing, 1.0), 1.0),
                "{:?} at 1.0",
                easing
            );
        }
    }

    #[test]
    fn test_linear() {
        assert!(approx_eq(Easing::linear(0.0), 0.0));
        assert!(approx_eq(Easing::linear(0.25), 0.25));
        assert!(approx_eq(Easing::linear(0.5), 0.5));
        assert!(approx_eq(Easing::linear(0.75), 0.75));
        assert!(approx_eq(Easing::linear(1.0), 1.0));
    }

    #[test]
    fn test_ease_in_quad() {
        assert!(approx_eq(Easing::ease_in_quad(0.0), 0.0));
        assert!(approx_eq(Easing::ease_in_quad(0.5), 0.25));
        assert!(approx_eq(Easing::ease_in_quad(1.0), 1.0));
        // ease_in_quad 在中间点应该小于线性
        assert!(Easing::ease_in_quad(0.3) < 0.3);
    }

    #[test]
    fn test_ease_out_quad() {
        assert!(approx_eq(Easing::ease_out_quad(0.0), 0.0));
        assert!(approx_eq(Easing::ease_out_quad(0.5), 0.75));
        assert!(approx_eq(Easing::ease_out_quad(1.0), 1.0));
        // ease_out_quad 在中间点应该大于线性
        assert!(Easing::ease_out_quad(0.3) > 0.3);
    }

    #[test]
    fn test_ease_in_out_quad() {
        assert!(approx_eq(Easing::ease_in_out_quad(0.0), 0.0));
        assert!(approx_eq(Easing::ease_in_out_quad(0.5), 0.5));
        assert!(approx_eq(Easing::ease_in_out_quad(1.0), 1.0));
        // ease_in_out_quad 在 0.25 应该小于 0.25
        assert!(Easing::ease_in_out_quad(0.25) < 0.25);
        // ease_in_out_quad 在 0.75 应该大于 0.75
        assert!(Easing::ease_in_out_quad(0.75) > 0.75);
    }

    #[test]
    fn test_ease_in_cubic() {
        assert!(approx_eq(Easing::ease_in_cubic(0.0), 0.0));
        assert!(approx_eq(Easing::ease_in_cubic(0.5), 0.125));
        assert!(approx_eq(Easing::ease_in_cubic(1.0), 1.0));
    }

    #[test]
    fn test_ease_out_cubic() {
        assert!(approx_eq(Easing::ease_out_cubic(0.0), 0.0));
        assert!(approx_eq(Easing::ease_out_cubic(0.5), 0.875));
        assert!(approx_eq(Easing::ease_out_cubic(1.0), 1.0));
    }

    #[test]
    fn test_ease_in_out_cubic() {
        assert!(approx_eq(Easing::ease_in_out_cubic(0.0), 0.0));
        assert!(approx_eq(Easing::ease_in_out_cubic(0.5), 0.5));
        assert!(approx_eq(Easing::ease_in_out_cubic(1.0), 1.0));
    }

    #[test]
    fn test_ease_in_sine() {
        assert!(approx_eq(Easing::ease_in_sine(0.0), 0.0));
        assert!(approx_eq(Easing::ease_in_sine(1.0), 1.0));
        // ease_in_sine 在中间点应该小于线性
        assert!(Easing::ease_in_sine(0.5) < 0.5);
    }

    #[test]
    fn test_ease_out_sine() {
        assert!(approx_eq(Easing::ease_out_sine(0.0), 0.0));
        assert!(approx_eq(Easing::ease_out_sine(1.0), 1.0));
        // ease_out_sine 在中间点应该大于线性
        assert!(Easing::ease_out_sine(0.5) > 0.5);
    }

    #[test]
    fn test_ease_in_out_sine() {
        assert!(approx_eq(Easing::ease_in_out_sine(0.0), 0.0));
        assert!(approx_eq(Easing::ease_in_out_sine(0.5), 0.5));
        assert!(approx_eq(Easing::ease_in_out_sine(1.0), 1.0));
    }

    #[test]
    fn test_clamping() {
        // 测试超出范围的值应该被 clamp（通过 calculate 方法）
        assert!(approx_eq(Easing::calculate(EasingType::Linear, -0.5), 0.0));
        assert!(approx_eq(Easing::calculate(EasingType::Linear, 1.5), 1.0));
    }

    #[test]
    fn test_monotonic_increase() {
        // 所有缓动函数应该是单调递增的
        let easings = [
            EasingType::Linear,
            EasingType::EaseInQuad,
            EasingType::EaseOutQuad,
            EasingType::EaseInOutQuad,
            EasingType::EaseInCubic,
            EasingType::EaseOutCubic,
            EasingType::EaseInOutCubic,
            EasingType::EaseInSine,
            EasingType::EaseOutSine,
            EasingType::EaseInOutSine,
        ];

        for easing in &easings {
            let mut prev = 0.0;
            for i in 1..=100 {
                let t = i as f32 / 100.0;
                let val = Easing::calculate(*easing, t);
                assert!(val >= prev, "{:?} not monotonic at t={}", easing, t);
                prev = val;
            }
        }
    }
}
