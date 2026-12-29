package io.github.zakuro.android;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.List;
import java.util.Map;

public final class ShaderScanCheck {
    private static final String ID = "000400000FF3FF00", OLD = "11111111-1111-1111-1111-111111111111", FRESH = "22222222-2222-2222-2222-222222222222";
    private static final String SWITCH = ".advanced.prepare_from_game";
    private static final Map<String, Object> ON = Map.of(ID + SWITCH, true);

    private static void require(boolean ok, String what) { if (!ok) throw new AssertionError(what); }

    private static void write(File file, String text) throws Exception {
        file.getParentFile().mkdirs();
        Files.write(file.toPath(), text.getBytes(StandardCharsets.UTF_8));
    }

    public static void main(String[] args) throws Exception {
        File dir = Files.createTempDirectory("shader-scan-check").toFile();
        try {
            onlyAGameThatIsSwitchedOnIsScanned(new File(dir, "switch"));
            aScanIsMadeOncePerRom(new File(dir, "once"));
            aScanThatKeepsFailingIsLeftAlone(new File(dir, "tries"));
            aScanGoesWithItsGame(new File(dir, "superseded"));
            aScanCountsAsStorage(new File(dir, "storage"));
        } finally { GameImport.remove(dir); }
        require(ShaderScan.lastPlayedFirst(Map.of("A", 5L, "B", 0L, "C", 9L)).equals(List.of("C", "A", "B")), "last played first");
        require(ShaderScan.largestFile(400L << 20) == 100L << 20 && ShaderScan.largestFile(8L << 30) == 512L << 20, "file limit follows free memory");
        System.out.println("Shader scan checks passed");
    }

    private static void onlyAGameThatIsSwitchedOnIsScanned(File version) throws Exception {
        write(new File(version, "game/game.3ds"), "rom");
        String other = "0004000000000001", allGames = GameSettings.DEFAULTS + SWITCH;
        require(ShaderScan.needed(Map.of(), ID, version, "1 1"), "on by default");
        require(!ShaderScan.needed(Map.of(ID + ".advanced.warm_before_start", false), ID, version, "1 1"), "off with the loading switch");
        require(!ShaderScan.needed(Map.of(ID + ".advanced.low_power", true), ID, version, "1 1"), "off by default in low-performance mode");
        require(ShaderScan.needed(Map.of(other + SWITCH, false), ID, version, "1 1"), "another game's switch does not count");
        require(ShaderScan.needed(ON, ID, version, "1 1"), "a game switched on is picked up by the next pass");
        require(ShaderScan.needed(Map.of(allGames, true), ID, version, "1 1"), "the all-games default counts");
        require(!ShaderScan.needed(Map.of(allGames, true, ID + SWITCH, false), ID, version, "1 1"), "a game's own off wins");
    }

    private static void aScanIsMadeOncePerRom(File version) throws Exception {
        File scan = new File(version, "data/vertex/scan.txt"), rom = new File(version, "game/game.3ds");
        write(rom, "1234567");
        require(ShaderScan.needed(ON, ID, version, "1 1"), "a game without a scan needs one");
        write(scan, "zakuro-scan 1\n7\n3\n0\n");
        require(ShaderScan.done(version) && !ShaderScan.needed(ON, ID, version, "2 2"), "the same game file is not scanned twice");
        write(rom, "12345678");
        require(ShaderScan.needed(ON, ID, version, "1 1"), "another game file is scanned again");
        write(rom, "1234567");
        for (String broken : new String[]{"", "zakuro-scan 1\n7\n3\n", "zakuro-scan 1\n7\n3\n0", "zakuro-scan 2\n7\n3\n0\n", "7\n7\n7\n7\n"}) {
            write(scan, broken);
            require(!ShaderScan.done(version), "a broken scan counts as none");
        }
    }

    private static void aScanThatKeepsFailingIsLeftAlone(File version) throws Exception {
        write(new File(version, "game/game.3ds"), "rom");
        new File(version, "data").mkdirs();
        ShaderScan.writeTries(version, "1 1", 1);
        require(ShaderScan.needed(ON, ID, version, "1 1"), "one failure is tried again");
        ShaderScan.writeTries(version, "1 1", 2);
        require(!ShaderScan.needed(ON, ID, version, "1 1") && ShaderScan.needed(ON, ID, version, "2 9"), "two failures wait for another app version");
        write(new File(version, "data/vertex.tries"), "junk");
        require(ShaderScan.needed(ON, ID, version, "1 1"), "a broken count is no count");
    }

    private static void aScanGoesWithItsGame(File files) throws Exception {
        File imports = new File(files, "imports"), was = new File(imports, OLD), now = new File(imports, FRESH);
        write(new File(files, "savedata/" + ID + "/user/save.bin"), "SAVE");
        SaveArchive.lock(files, ID).close();
        write(new File(imports, ID + ".active"), FRESH);
        for (File version : new File[]{was, now}) write(new File(version, "game/game.3ds"), "rom");
        for (String name : new String[]{"vertex/index.tsv", "vertex/0.bin", "vertex.new/0.pica", "vertex.tries"}) write(new File(was, "data/" + name), "x");
        write(new File(now, "data/vertex/scan.txt"), "x");
        GameImport.dropSuperseded(files, ID, was, now);
        require(!was.exists() && new File(now, "data/vertex/scan.txt").isFile(), "an old scan does not keep an old import alive");
        for (String kept : new String[]{"data/vertex.old/0.bin", "data/vertex/deep/0.bin", "data/states/vertex/0.bin"}) require(!ShaderScan.owns(kept), kept);
    }

    private static void aScanCountsAsStorage(File files) throws Exception {
        write(new File(files, "imports/" + ID + ".active"), FRESH);
        write(new File(files, "imports/" + FRESH + "/game/game.3ds"), "rom");
        long before = StorageUse.usage(files).get(0).total();
        write(new File(files, "imports/" + FRESH + "/data/vertex/0.bin"), "12345");
        require(StorageUse.usage(files).get(0).total() == before + 5, "a scan counts into its game's storage");
        StorageUse.clearShaderCache(files, ID);
        require(new File(files, "imports/" + FRESH + "/data/vertex/0.bin").isFile(), "clearing the shader cache keeps the scan");
    }
}
