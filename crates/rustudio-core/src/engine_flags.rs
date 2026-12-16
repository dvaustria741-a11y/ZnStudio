//! Default engine configuration variables.

/// Built-in default of an engine variable `name` (without scope/type prefix),
/// used by `settings():GetFVariable` and engine subsystems when no runtime
/// override is configured.
pub fn engine_variable(name: &str) -> Option<&'static str> {
    match name {
        "LuaAppErrorReporterRateLimitThreshold" => Some("10"),
        "LuaAppErrorReporterRateLimitIntervalInSec" => Some("5"),
        "MaxMissedWorldStepsRemembered" => Some("12"),
        "LuaGcMaxKb" => Some("200"),
        "HumanoidApplyDescriptionErrorMessage" => Some("false"),
        "ImprovedProximityPromptCheatDetection" => Some("false"),
        "ValidatePromptHoldDuration" => Some("false"),
        "ValidateEnabledProximityPromptThreePhaseRolloutProperty" => Some("false"),
        "ValidateEnabledProximityPromptDefaultEnabled" => Some("false"),
        "PromptUIScalingFactor" => Some("2000"),
        "PromptUIGraceFactor" => Some("500"),
        "SimEditableMemoryBudgetThreshold" => Some("3072"),
        "SimEditableMemoryBudgetHigh" => Some("52428800"),
        "SimEditableMemoryBudgetLow" => Some("26214400"),
        "SimEditableMemoryBudgetUnfixedEM" => Some("10485760"),
        "EditableMeshFixedSizeTriangleCost" => Some("false"),
        "SimEditableMeshQuads14" => Some("false"),
        "WrapTextureTransferOptionalReferenceCage" => Some("false"),
        "Color3ContrastMethods" => Some("false"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Engine defaults scripts and the physics step rely on
    /// (`MaxMissedWorldStepsRemembered` 12 matches `mech::MAX_PHYSICS_STEPS`).
    #[test]
    fn engine_defaults_return_expected_values() {
        assert_eq!(engine_variable("LuaAppErrorReporterRateLimitThreshold"), Some("10"));
        assert_eq!(engine_variable("LuaAppErrorReporterRateLimitIntervalInSec"), Some("5"));
        assert_eq!(engine_variable("MaxMissedWorldStepsRemembered"), Some("12"));
        assert_eq!(engine_variable("LuaGcMaxKb"), Some("200"));
        assert_eq!(engine_variable("NoSuchVariableAnywhere"), None);
    }
}
