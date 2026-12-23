use pumpkin_data::{
    BlockState,
    material_rule::{ConditionMaterialRule, MaterialRule, SequenceMaterialRule},
};

use super::MaterialRuleContext;
use crate::{
    ProtoChunk,
    generation::{
        noise::router::surface_height_sampler::SurfaceHeightEstimateSampler,
        surface::test_condition,
    },
};

#[cfg(all(target_vendor = "ps3", feature = "ps3-terrain"))]
pub(crate) enum PreparedRule<'a> {
    Block(&'static BlockState),
    Ore(&'a pumpkin_data::material_rule::OreVeinMaterialRule),
    AboveSurface(&'a MaterialRule),
    Gradient(
        &'a pumpkin_data::material_rule::VerticalGradientMaterialCondition,
        &'a MaterialRule,
    ),
    Other(&'a MaterialRule),
}

#[cfg(all(target_vendor = "ps3", feature = "ps3-terrain"))]
impl<'a> PreparedRule<'a> {
    /// Flatten only unconditional sequences. Nested rules still run after their guard.
    pub(crate) fn collect(
        rule: &'a MaterialRule,
        biomes: &crate::chunk_system::generation_cache::SurfaceBiomeNeighborhood,
        out: &mut Vec<Self>,
    ) {
        use pumpkin_data::material_rule::MaterialCondition;

        match rule {
            MaterialRule::Sequence(sequence) => {
                for child in sequence.sequence {
                    Self::collect(child, biomes, out);
                }
            }
            MaterialRule::Block(block) => out.push(Self::Block(block.result_state)),
            MaterialRule::OreVein(ore) => out.push(Self::Ore(ore)),
            MaterialRule::Condition(condition) => match &condition.if_true {
                MaterialCondition::Biome(biome)
                    if !biome.biome_is.iter().any(|b| biomes.contains_biome(b.id)) => {}
                MaterialCondition::AbovePreliminarySurface(_) => {
                    out.push(Self::AboveSurface(condition.then_run));
                }
                MaterialCondition::VerticalGradient(gradient) => {
                    out.push(Self::Gradient(gradient, condition.then_run));
                }
                _ => out.push(Self::Other(rule)),
            },
            _ => out.push(Self::Other(rule)),
        }
    }

    #[inline]
    pub(crate) fn apply(
        &self,
        chunk: &mut ProtoChunk,
        context: &mut MaterialRuleContext,
        heights: &mut SurfaceHeightEstimateSampler,
    ) -> Option<&'static BlockState> {
        let rule = match self {
            Self::Block(state) => return Some(*state),
            Self::Ore(ore) => return context.try_apply_ore_vein(ore),
            Self::AboveSurface(rule) => {
                if !super::SurfaceMaterialCondition::test(context, heights) {
                    return None;
                }
                rule
            }
            Self::Gradient(gradient, rule) => {
                if !super::test_vertical_gradient(gradient, context) {
                    return None;
                }
                rule
            }
            Self::Other(rule) => rule,
        };
        try_apply_material_rule(rule, chunk, context, heights)
    }
}

pub fn try_apply_material_rule(
    rule: &MaterialRule,
    chunk: &mut ProtoChunk,
    context: &mut MaterialRuleContext,
    surface_height_estimate_sampler: &mut SurfaceHeightEstimateSampler,
) -> Option<&'static BlockState> {
    match rule {
        MaterialRule::Badlands(_badlands) => Some(BadLandsMaterialRule::try_apply(context)),
        MaterialRule::Block(block) => Some(BlockMaterialRule::try_apply(block.result_state)),
        MaterialRule::Sequence(sequence) => {
            try_apply_sequence(sequence, chunk, context, surface_height_estimate_sampler)
        }
        MaterialRule::Condition(condition) => {
            try_apply_condition(condition, chunk, context, surface_height_estimate_sampler)
        }
        MaterialRule::OreVein(ore_vein) => context.try_apply_ore_vein(ore_vein),
    }
}

pub struct BadLandsMaterialRule;

impl BadLandsMaterialRule {
    pub fn try_apply(context: &mut MaterialRuleContext) -> &'static BlockState {
        context.terrain_builder.get_terracotta_block(
            context.block_pos_x,
            context.block_pos_y,
            context.block_pos_z,
        )
    }
}

pub struct BlockMaterialRule;

impl BlockMaterialRule {
    pub const fn try_apply(state: &'static BlockState) -> &'static BlockState {
        state
    }
}

pub fn try_apply_sequence(
    rule: &SequenceMaterialRule,
    chunk: &mut ProtoChunk,
    context: &mut MaterialRuleContext,
    surface_height_estimate_sampler: &mut SurfaceHeightEstimateSampler,
) -> Option<&'static BlockState> {
    for seq in rule.sequence {
        if let Some(state) =
            try_apply_material_rule(seq, chunk, context, surface_height_estimate_sampler)
        {
            return Some(state);
        }
    }
    None
}

pub fn try_apply_condition(
    rule: &ConditionMaterialRule,
    chunk: &mut ProtoChunk,
    context: &mut MaterialRuleContext,
    surface_height_estimate_sampler: &mut SurfaceHeightEstimateSampler,
) -> Option<&'static BlockState> {
    if test_condition(
        &rule.if_true,
        chunk,
        context,
        surface_height_estimate_sampler,
    ) {
        return try_apply_material_rule(
            rule.then_run,
            chunk,
            context,
            surface_height_estimate_sampler,
        );
    }
    None
}
