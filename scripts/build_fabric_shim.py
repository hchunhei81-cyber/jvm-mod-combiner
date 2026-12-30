#!/usr/bin/env python3
"""Build sandbox/fabric/mods/combiner-create-shim.jar (read-only on the Create JAR)."""
import zipfile, json, subprocess, tempfile, pathlib, os, sys, re

ROOT = pathlib.Path(__file__).resolve().parent.parent
SRC = ROOT / "sandbox/mods/create-1.21.1-6.0.10.jar"
OUT = ROOT / "sandbox/fabric/mods/combiner-create-shim.jar"
JAVAC = "/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home/bin/javac"
MAX_BLOCK_TEX = 600
MAX_ENTRY = 4 * 1024 * 1024
NAME_RE = re.compile(r"^[a-z0-9_]+$")

STUB = "package net.fabricmc.api;\npublic interface ModInitializer { void onInitialize(); }\n"

MOD = r'''package com.jvmcombiner.shim;

import java.io.*;
import java.lang.reflect.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.function.Supplier;

public class CreateShimMod implements net.fabricmc.api.ModInitializer {
    private static final String NS = "create";

    @Override
    public void onInitialize() {
        int count = 0;
        boolean tab = false;
        try {
            List<String> names = readItems();
            Class<?> regs = Class.forName("net.minecraft.class_7923");
            Class<?> registry = Class.forName("net.minecraft.class_2378");
            Class<?> ident = Class.forName("net.minecraft.class_2960");
            Class<?> itemC = Class.forName("net.minecraft.class_1792");
            Class<?> settings = Class.forName("net.minecraft.class_1792$class_1793");
            Object itemReg = regs.getField("field_41178").get(null);
            Method of = ident.getMethod("method_60655", String.class, String.class);
            Method register = null;
            for (Method m : registry.getMethods()) {
                if (m.getName().equals("method_10230") && m.getParameterCount() == 3
                        && m.getParameterTypes()[1] == ident) { register = m; break; }
            }
            if (register == null) throw new NoSuchMethodException("Registry.register");
            Constructor<?> itemCtor = itemC.getConstructor(settings);
            List<Object> items = new ArrayList<>();
            for (String n : names) {
                try {
                    Object s = settings.getConstructor().newInstance();
                    Object item = itemCtor.newInstance(s);
                    register.invoke(null, itemReg, of.invoke(null, NS, n), item);
                    items.add(item);
                    count++;
                } catch (Throwable t) {
                    System.out.println("[CreateShim] skip item " + n + ": " + t);
                }
            }
            try {
                tab = registerTab(regs, ident, of, register, items);
            } catch (Throwable t) {
                System.out.println("[CreateShim] creative tab failed: " + t);
            }
        } catch (Throwable t) {
            System.out.println("[CreateShim] initialization error (ignored): " + t);
        }
        System.out.println("[CreateShim] registered " + count + " items; creative tab registered=" + tab);
    }

    private static boolean registerTab(Class<?> regs, Class<?> ident, Method of, Method register,
                                       List<Object> items) throws Throwable {
        if (items.isEmpty()) return false;
        Class<?> group = Class.forName("net.minecraft.class_1761");
        Class<?> text = Class.forName("net.minecraft.class_2561");
        Class<?> stackC = Class.forName("net.minecraft.class_1799");
        Class<?> convertible = Class.forName("net.minecraft.class_1935");
        Class<?> builderC = Class.forName("net.minecraft.class_1761$class_7913");
        Class<?> genC = Class.forName("net.minecraft.class_1761$class_7914");
        Class<?> entriesC = Class.forName("net.minecraft.class_1761$class_7704");
        Object groupReg = regs.getField("field_44687").get(null);
        Object builder = group.getMethod("method_47324").invoke(null);
        Object title = text.getMethod("method_43471", String.class).invoke(null, "itemGroup.create.base");
        builderC.getMethod("method_47321", text).invoke(builder, title);
        final Object first = items.get(0);
        final Constructor<?> sc = stackC.getConstructor(convertible);
        Supplier<Object> icon = () -> {
            try { return sc.newInstance(first); } catch (Throwable t) { throw new RuntimeException(t); }
        };
        builderC.getMethod("method_47320", Supplier.class).invoke(builder, icon);
        Method add = entriesC.getMethod("method_45421", convertible);
        Object gen = Proxy.newProxyInstance(genC.getClassLoader(), new Class<?>[]{genC}, (p, m, a) -> {
            if (m.getDeclaringClass() == Object.class) return null;
            for (Object it : items) add.invoke(a[1], it);
            return null;
        });
        builderC.getMethod("method_47317", genC).invoke(builder, gen);
        Object g = builderC.getMethod("method_47324").invoke(builder);
        register.invoke(null, groupReg, of.invoke(null, NS, "base"), g);
        return true;
    }

    private static List<String> readItems() throws IOException {
        List<String> out = new ArrayList<>();
        try (InputStream in = CreateShimMod.class.getResourceAsStream("/combiner_shim_items.txt")) {
            if (in == null) return out;
            BufferedReader r = new BufferedReader(new InputStreamReader(in, StandardCharsets.UTF_8));
            String l;
            while ((l = r.readLine()) != null) { l = l.trim(); if (!l.isEmpty()) out.add(l); }
        }
        return out;
    }
}
'''

def safe(name):
    return not (name.startswith("/") or "\\" in name or ".." in name.split("/") or ":" in name)

def main():
    if not SRC.is_file():
        sys.exit(f"missing {SRC}")
    files = {}
    stats = dict(items=0, recipes=0, item_tex=0, block_tex=0, lang=0, skipped_recipes=0)
    with zipfile.ZipFile(SRC) as z:
        infos = {}
        for i in z.infolist():
            if not safe(i.filename):
                sys.exit(f"unsafe zip entry rejected: {i.filename!r}")
            if (i.external_attr >> 16) & 0o170000 == 0o120000:
                sys.exit(f"symlink entry rejected: {i.filename!r}")
            infos[i.filename] = i
        def rd(n):
            i = infos[n]
            if i.file_size > MAX_ENTRY:
                return None
            return z.read(n)
        items = []
        for n in sorted(infos):
            if infos[n].is_dir():
                continue
            if n in ("assets/create/lang/en_us.json", "assets/create/lang/zh_cn.json"):
                d = rd(n)
                if d: files[n] = d; stats["lang"] += 1
            elif re.fullmatch(r"assets/create/models/item/[^/]+\.json", n):
                d = rd(n)
                if d is None: continue
                files[n] = d
                base = n.rsplit("/", 1)[1][:-5]
                if NAME_RE.match(base): items.append(base)
            elif re.fullmatch(r"assets/create/textures/item/[^/]+\.(png|png\.mcmeta)", n):
                d = rd(n)
                if d: files[n] = d; stats["item_tex"] += n.endswith(".png")
            elif re.fullmatch(r"data/create/recipe/[^/]+\.json", n):
                d = rd(n)
                try:
                    j = json.loads(d)
                    if j.get("type") not in ("minecraft:crafting_shaped", "minecraft:crafting_shapeless") \
                            or "neoforge:conditions" in j or "fabric:load_conditions" in j:
                        stats["skipped_recipes"] += 1; continue
                except Exception:
                    stats["skipped_recipes"] += 1; continue
                files[n] = d; stats["recipes"] += 1
        # block textures: only those referenced by included models, capped
        refs = set()
        for n, d in files.items():
            if "/models/item/" in n:
                try:
                    for v in json.loads(d).get("textures", {}).values():
                        if isinstance(v, str) and v.startswith("create:block/"):
                            refs.add(v[len("create:"):])
                except Exception:
                    pass
        for r in sorted(refs):
            if stats["block_tex"] >= MAX_BLOCK_TEX: break
            for suffix in (".png", ".png.mcmeta"):
                n = f"assets/create/textures/{r}{suffix}"
                if n in infos and safe(n):
                    d = rd(n)
                    if d: files[n] = d
                    if suffix == ".png" and d: stats["block_tex"] += 1
    items = sorted(set(items))
    stats["items"] = len(items)
    files["combiner_shim_items.txt"] = ("\n".join(items) + "\n").encode()
    files["fabric.mod.json"] = json.dumps({
        "schemaVersion": 1, "id": "combiner_create_shim", "version": "0.1.0",
        "name": "Combiner Create Shim", "environment": "*",
        "entrypoints": {"main": ["com.jvmcombiner.shim.CreateShimMod"]},
        "depends": {"fabricloader": ">=0.15.0", "minecraft": "1.21.1"}}, indent=2).encode()

    with tempfile.TemporaryDirectory() as td:
        td = pathlib.Path(td)
        stub = td / "stub/net/fabricmc/api/ModInitializer.java"
        stub.parent.mkdir(parents=True); stub.write_text(STUB)
        mod = td / "src/com/jvmcombiner/shim/CreateShimMod.java"
        mod.parent.mkdir(parents=True); mod.write_text(MOD)
        cls = td / "classes"; cls.mkdir()
        subprocess.run([JAVAC, "--release", "21", "-d", str(cls), str(stub), str(mod)], check=True)
        # drop stub classes
        shutil_rm = cls / "net"
        import shutil; shutil.rmtree(shutil_rm)
        for p in cls.rglob("*.class"):
            files[str(p.relative_to(cls))] = p.read_bytes()

    OUT.parent.mkdir(parents=True, exist_ok=True)
    tmp = OUT.with_suffix(".jar.tmp")
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as zo:
        for n in sorted(files):
            zo.writestr(zipfile.ZipInfo(n, (2020, 1, 1, 0, 0, 0)), files[n], zipfile.ZIP_DEFLATED)
    os.replace(tmp, OUT)
    print(f"wrote {OUT}: {stats}")

if __name__ == "__main__":
    main()
