package net.fabricmc.loader.api;

public abstract class FabricLoader {
    private static FabricLoader instance;

    public static FabricLoader getInstance() {
        return instance;
    }

    public static void setInstance(FabricLoader value) {
        instance = value;
    }

    public abstract MappingResolver getMappingResolver();
}
