package io.github.zakuro.android;

import java.io.File;
import java.io.IOException;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.HashMap;
import java.util.Map;

public final class CustomDriverCheck {
    private static final String GAME = "0004000000175E00", OTHER = "00040000001B5100", ALL = GameSettings.DEFAULTS;
    private static final String ONE = "01234567-89ab-cdef-0123-456789abcdef", TWO = "11234567-89ab-cdef-0123-456789abcdef";
    private static int checks;
    private static void require(boolean ok) { checks++; if (!ok) throw new AssertionError("Check " + checks); }
    private static GameSettings game(Map<String, Object> prefs) { return GameSettings.from(prefs, GAME); }
    private static byte[] library() {
        byte[] header = new byte[64];
        header[0] = 127; header[1] = 'E'; header[2] = 'L'; header[3] = 'F'; header[4] = 2; header[5] = 1; header[16] = 3; header[18] = (byte) 183;
        return header;
    }
    private static File driver(File files, String id, byte[] library) throws IOException {
        File folder = new File(files, "drivers/" + id); Files.createDirectories(folder.toPath());
        Files.write(new File(folder, "vulkan.so").toPath(), library); return folder;
    }
    private static CustomDriver.Start start(File files, String driver, String game) { return CustomDriver.start(files, driver, game, folder -> "vulkan.so"); }

    private static void choices() {
        Map<String, Object> prefs = new HashMap<>();
        require(game(prefs).usedDriver().isEmpty() && game(prefs).driverChoice().isEmpty() && !game(prefs).loadsCustomDriver());
        require(GameSettings.from(prefs, ALL).driverChoice().equals(GameSettings.SYSTEM_DRIVER));

        prefs.put(ALL + ".driver", ONE); prefs.put(ALL + ".advanced.custom_driver", true);
        require(GameSettings.from(prefs, ALL).usedDriver().equals(ONE));
        require(game(prefs).usedDriver().equals(ONE) && game(prefs).driverChoice().isEmpty() && game(prefs).inheritedDriver().equals(ONE));
        require(game(prefs).json().contains("\"custom_driver\":true"));

        prefs.put(GAME + ".driver", ""); require(game(prefs).usedDriver().equals(ONE));
        prefs.put(GAME + ".driver", GameSettings.SYSTEM_DRIVER);
        require(game(prefs).usedDriver().isEmpty() && game(prefs).json().contains("\"custom_driver\":false"));
        require(GameSettings.from(prefs, OTHER).usedDriver().equals(ONE));

        prefs.put(GAME + ".driver", TWO);
        require(game(prefs).driverChoice().equals(GameSettings.SYSTEM_DRIVER) && game(prefs).usedDriver().isEmpty());
        prefs.put(GAME + ".advanced.custom_driver", true); require(game(prefs).usedDriver().equals(TWO));
        prefs.put(GAME + ".advanced.low_power", true); require(!game(prefs).loadsCustomDriver());
        prefs.remove(GAME + ".advanced.low_power");
        for (Object damaged : Arrays.asList("../../elsewhere", 7, "", "System")) { prefs.put(GAME + ".driver", damaged); require(game(prefs).usedDriver().equals(ONE)); }

        GameSettings draft = game(prefs);
        for (String choice : Arrays.asList("", GameSettings.SYSTEM_DRIVER, TWO, "")) { draft.chooseDriver(choice); require(draft.driverChoice().equals(choice)); }
        GameSettings running = draft.copy(); draft.chooseDriver(ONE); require(running.liveChanges(draft) != null);
        draft.chooseDriver(TWO); require(running.liveChanges(draft) == null);
        draft.chooseDriver(GameSettings.SYSTEM_DRIVER); require(running.liveChanges(draft) == null);
    }

    private static void fallback(File files) throws IOException {
        CustomDriver.Start system = start(files, "", GAME); require(system.folder == null && system.notice == null);
        CustomDriver.Start missing = start(files, ONE, GAME); require(missing.folder == null && missing.notice.equals(CustomDriver.UNUSABLE));
        File folder = driver(files, ONE, library());
        CustomDriver.Start good = start(files, ONE, GAME);
        require(good.folder.equals(folder.getCanonicalFile()) && good.library.equals("vulkan.so") && good.notice == null);
        require(CustomDriver.start(files, ONE, GAME, at -> { throw new IOException("Damaged meta.json"); }).notice.equals(CustomDriver.UNUSABLE));
        require(CustomDriver.start(files, ONE, GAME, at -> "gone.so").folder == null);
        driver(files, TWO, new byte[10]); require(start(files, TWO, GAME).notice.equals(CustomDriver.UNUSABLE));
        require(start(files, "..", GAME).folder == null && start(files, ".", GAME).folder == null);
        File outside = Files.createTempDirectory("outside-driver-").toFile();
        Files.write(new File(outside, "vulkan.so").toPath(), library());
        try {
            Files.createSymbolicLink(new File(files, "drivers/linked").toPath(), outside.toPath());
            require(start(files, "linked", GAME).folder == null);
        } catch (IOException | UnsupportedOperationException e) { System.out.println("skipped: linked driver folder"); }
    }

    private static void crashAtStart(File files) {
        CustomDriver.waitingForPicture(files, ONE, GAME, true);
        CustomDriver.waitingForPicture(files, ONE, GAME, false);
        require(start(files, ONE, GAME).folder != null);

        CustomDriver.waitingForPicture(files, ONE, GAME, true);
        for (int again = 0; again < 3; again++) { CustomDriver.Start after = start(files, ONE, GAME); require(after.folder == null && after.notice.equals(CustomDriver.STOPPED)); }
        require(start(files, ONE, OTHER).folder != null);
        CustomDriver.tryAgain(files, TWO); require(start(files, ONE, GAME).folder == null);
        CustomDriver.tryAgain(files, ONE); require(start(files, ONE, GAME).folder != null);
        CustomDriver.tryAgain(files, "");

        require(CustomDriver.blamesDriver("Could not start Vulkan.") && CustomDriver.blamesDriver("The selected custom driver cannot supply"));
        require(!CustomDriver.blamesDriver("The game file is missing") && !CustomDriver.blamesDriver(null));
    }

    private static void loadingBar(File files) {
        CustomDriver.Watch closedEarly = new CustomDriver.Watch(files, ONE, GAME);
        closedEarly.waiting(); closedEarly.left();
        require(!CustomDriver.stopped(files, ONE, GAME));

        CustomDriver.Watch barShown = new CustomDriver.Watch(files, ONE, GAME);
        barShown.waiting(); require(CustomDriver.stopped(files, ONE, GAME));
        barShown.reached(); require(!CustomDriver.stopped(files, ONE, GAME));
        barShown.waiting(); require(!CustomDriver.stopped(files, ONE, GAME));
        barShown.failed(); require(CustomDriver.stopped(files, ONE, GAME));
        CustomDriver.tryAgain(files, ONE);
    }

    public static void main(String[] args) throws Exception {
        File files = Files.createTempDirectory("custom-driver-").toFile();
        choices(); fallback(files); crashAtStart(files); loadingBar(files);
        System.out.println("CustomDriver: " + checks + " checks passed");
    }
}
