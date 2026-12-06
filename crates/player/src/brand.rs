//! Names from brand.toml (the only place the visible name lives), fixed at build time by build.rs.
pub const DISPLAY_NAME: &str = env!("BRAND_DISPLAY_NAME");
pub const COMMAND: &str = env!("BRAND_COMMAND");
pub const BUNDLE_ID: &str = env!("BRAND_BUNDLE_ID");
pub const CONFIG_DIR: &str = env!("BRAND_CONFIG_DIR");

/// Environment variable prefix, derived from the neutral config folder name (vanjobber-player -> VANJOBBER_PLAYER).
pub fn env_var(suffix: &str) -> String {
    format!("{}_{}", CONFIG_DIR.to_uppercase().replace('-', "_"), suffix)
}
