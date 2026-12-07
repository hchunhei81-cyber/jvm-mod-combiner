package net.fabricmc.loader.api;

public interface MappingResolver {
    String mapClassName(String namespace, String className);

    String mapMethodName(
            String namespace,
            String owner,
            String name,
            String descriptor);
}
