pub const DEFAULT_MAX_LINES: usize = 2_000;
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;

pub fn format_size(bytes: usize) -> String {
    // Display-only rounding; the u64 -> f64 precision loss is irrelevant here.
    #[allow(clippy::cast_precision_loss)]
    const fn to_f64(bytes: usize) -> f64 {
        bytes as f64
    }

    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", to_f64(bytes) / 1024.0)
    } else {
        format!("{:.1}MB", to_f64(bytes) / (1024.0 * 1024.0))
    }
}
