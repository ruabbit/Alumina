use icicle_vm::cpu::{Config, ShadowStackState};

pub(crate) fn cpu_config(jit: bool) -> Config {
    Config {
        enable_jit: jit,
        optimize_block: false,
        shadow_stack: ShadowStackState::Disabled,
        ..Config::from_target_triple("armv7-none")
    }
}
