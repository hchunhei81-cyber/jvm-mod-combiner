package com.jvmcombiner.agent;

import java.util.Arrays;

/**
 * Standalone regression self-test for {@link CombinerBusAgent#resolvePairedTwoBlockOffset(String)}.
 *
 * Covers:
 * - Beds: north/south/east/west x foot/head (8 combinations + symmetry invariant)
 * - Doors: lower/upper (multiple door types + symmetry invariant)
 * - Boundary/negative cases: null, empty, air, normal blocks, missing/invalid properties
 */
public final class TwoBlockPairSelfTest {
    private static int passed = 0;

    private TwoBlockPairSelfTest() {}

    private static void assertOffset(String desc, int[] expected, String label) {
        int[] actual = CombinerBusAgent.resolvePairedTwoBlockOffset(desc);
        if (!Arrays.equals(expected, actual)) {
            throw new AssertionError(
                "FAIL [" + label + "] input=" + desc
                    + " expected=" + Arrays.toString(expected)
                    + " actual=" + Arrays.toString(actual)
            );
        }
        passed++;
    }

    private static void assertNullOffset(String desc, String label) {
        int[] actual = CombinerBusAgent.resolvePairedTwoBlockOffset(desc);
        if (actual != null) {
            throw new AssertionError(
                "FAIL [" + label + "] input=" + desc
                    + " expected=null actual=" + Arrays.toString(actual)
            );
        }
        passed++;
    }

    private static void assertOpposite(String descA, String descB, String label) {
        int[] a = CombinerBusAgent.resolvePairedTwoBlockOffset(descA);
        int[] b = CombinerBusAgent.resolvePairedTwoBlockOffset(descB);
        if (a == null || b == null || a.length != 3 || b.length != 3
                || (a[0] + b[0]) != 0 || (a[1] + b[1]) != 0 || (a[2] + b[2]) != 0) {
            throw new AssertionError(
                "FAIL [symmetry:" + label + "] a=" + Arrays.toString(a) + " b=" + Arrays.toString(b)
            );
        }
        passed++;
    }

    public static void main(String[] args) {
        // 1. Beds: all 4 horizontal facings x {foot, head}
        String bedNorthFoot = "minecraft:red_bed[facing=north,occupied=false,part=foot]";
        String bedNorthHead = "minecraft:red_bed[facing=north,occupied=false,part=head]";
        assertOffset(bedNorthFoot, new int[]{0, 0, -1}, "bed_north_foot");
        assertOffset(bedNorthHead, new int[]{0, 0, 1}, "bed_north_head");
        assertOpposite(bedNorthFoot, bedNorthHead, "bed_north");

        String bedSouthFoot = "minecraft:orange_bed[facing=south,occupied=true,part=foot]";
        String bedSouthHead = "minecraft:orange_bed[facing=south,occupied=true,part=head]";
        assertOffset(bedSouthFoot, new int[]{0, 0, 1}, "bed_south_foot");
        assertOffset(bedSouthHead, new int[]{0, 0, -1}, "bed_south_head");
        assertOpposite(bedSouthFoot, bedSouthHead, "bed_south");

        String bedWestFoot = "minecraft:white_bed[facing=west,occupied=false,part=foot]";
        String bedWestHead = "minecraft:white_bed[facing=west,occupied=false,part=head]";
        assertOffset(bedWestFoot, new int[]{-1, 0, 0}, "bed_west_foot");
        assertOffset(bedWestHead, new int[]{1, 0, 0}, "bed_west_head");
        assertOpposite(bedWestFoot, bedWestHead, "bed_west");

        String bedEastFoot = "minecraft:cyan_bed[facing=east,occupied=false,part=foot]";
        String bedEastHead = "minecraft:cyan_bed[facing=east,occupied=false,part=head]";
        assertOffset(bedEastFoot, new int[]{1, 0, 0}, "bed_east_foot");
        assertOffset(bedEastHead, new int[]{-1, 0, 0}, "bed_east_head");
        assertOpposite(bedEastFoot, bedEastHead, "bed_east");

        // 2. Doors: lower / upper
        String oakLower = "minecraft:oak_door[facing=north,half=lower,hinge=left,open=false,powered=false]";
        String oakUpper = "minecraft:oak_door[facing=north,half=upper,hinge=left,open=false,powered=false]";
        assertOffset(oakLower, new int[]{0, 1, 0}, "oak_door_lower");
        assertOffset(oakUpper, new int[]{0, -1, 0}, "oak_door_upper");
        assertOpposite(oakLower, oakUpper, "oak_door");

        assertOffset("minecraft:iron_door[facing=east,half=lower,open=true]", new int[]{0, 1, 0}, "iron_door_lower");
        assertOffset("minecraft:spruce_door[facing=west,half=upper,open=true]", new int[]{0, -1, 0}, "spruce_door_upper");

        // 3. Boundary & negative cases
        assertNullOffset(null, "null_input");
        assertNullOffset("", "empty_string");
        assertNullOffset("minecraft:air", "air_plain");
        assertNullOffset("minecraft:cave_air", "cave_air");
        assertNullOffset("minecraft:void_air", "void_air");
        assertNullOffset("minecraft:stone", "normal_block_no_props");
        assertNullOffset("minecraft:oak_stairs[facing=north,half=bottom,shape=straight]", "stairs_with_half");
        assertNullOffset("minecraft:chest[facing=east,type=left,waterlogged=false]", "chest_with_props");
        assertNullOffset("[facing=north,part=foot]", "leading_bracket_no_id");
        assertNullOffset("minecraft:oak_door", "door_without_props");
        assertNullOffset("minecraft:oak_door[facing=north,open=true]", "door_missing_half");
        assertNullOffset("minecraft:red_bed", "bed_without_props");
        assertNullOffset("minecraft:red_bed[facing=north,occupied=false]", "bed_missing_part");
        assertNullOffset("minecraft:red_bed[occupied=false,part=foot]", "bed_missing_facing");
        assertNullOffset("minecraft:red_bed[facing=up,part=foot]", "bed_invalid_facing");

        System.out.println("TwoBlockPairSelfTest PASS (checks=" + passed + ")");
    }
}
