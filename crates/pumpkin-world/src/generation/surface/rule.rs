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
    Biome(
        crate::chunk_system::generation_cache::SurfaceBiomeMask,
        &'a ConditionMaterialRule,
    ),
    AboveSurface(&'a MaterialRule),
    Gradient(
        &'a pumpkin_data::material_rule::VerticalGradientMaterialCondition,
        (i32, i32),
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
        context: &MaterialRuleContext,
        out: &mut Vec<Self>,
    ) {
        use pumpkin_data::material_rule::MaterialCondition;

        match rule {
            MaterialRule::Sequence(sequence) => {
                for child in sequence.sequence {
                    Self::collect(child, biomes, context, out);
                }
            }
            MaterialRule::Block(block) => out.push(Self::Block(block.result_state)),
            MaterialRule::OreVein(ore) => {
                if context
                    .vein_context
                    .as_deref()
                    .is_some_and(|v| v.may_contain_ore(ore.is_iron))
                {
                    out.push(Self::Ore(ore));
                }
            }
            MaterialRule::Condition(condition) => match &condition.if_true {
                MaterialCondition::Biome(biome) => {
                    use crate::chunk_system::generation_cache::SurfaceBiomeMask;

                    if biome.biome_is.iter().any(|b| biomes.contains_biome(b.id)) {
                        out.push(match SurfaceBiomeMask::new(biomes, biome.biome_is) {
                            Some(mask) => Self::Biome(mask, condition),
                            None => Self::Other(rule),
                        });
                    }
                }
                MaterialCondition::AbovePreliminarySurface(_) => {
                    out.push(Self::AboveSurface(condition.then_run));
                }
                MaterialCondition::VerticalGradient(gradient) => {
                    let bounds = super::gradient_bounds(gradient, context);
                    out.push(Self::Gradient(gradient, bounds, condition.then_run));
                }
                _ => out.push(Self::Other(rule)),
            },
            _ => out.push(Self::Other(rule)),
        }
    }

    // A fixed block can be reused below the preliminary surface if every
    // earlier rule is known to miss, independently of the column.
    pub(crate) fn below_surface(rules: &[Self], y: i32) -> Option<&'static BlockState> {
        for rule in rules {
            match rule {
                Self::AboveSurface(_) => {}
                Self::Gradient(_, (below, _), MaterialRule::Block(block)) if y <= *below => {
                    return Some(block.result_state);
                }
                Self::Gradient(_, (below, above), _) if y > *below && y >= *above => {}
                Self::Ore(ore) if !(ore.min_y..ore.max_y).contains(&y) => {}
                Self::Biome(mask, _) if !mask.may_match(y) => {}
                Self::Block(state) => return Some(*state),
                _ => return None,
            }
        }
        None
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
            Self::Biome(mask, condition) => {
                match mask.test(
                    context.block_pos_x,
                    context.block_pos_y,
                    context.block_pos_z,
                ) {
                    Some(false) => return None,
                    Some(true) => condition.then_run,
                    None => return try_apply_condition(condition, chunk, context, heights),
                }
            }
            Self::AboveSurface(rule) => {
                if !super::SurfaceMaterialCondition::test(context, heights) {
                    return None;
                }
                rule
            }
            Self::Gradient(gradient, bounds, rule) => {
                if !super::test_gradient_at(gradient, context, *bounds) {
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
