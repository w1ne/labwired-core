from pathlib import Path

Import("env")  # type: ignore[name-defined]  # PlatformIO supplies env

# A clean target can run before PlatformIO installs the framework package.
if not env.IsCleanTarget():
    framework = Path(env.PioPlatform().get_package_dir("framework-arduinoespressif32"))
    packages = framework.parent
    project = env.subst("$PROJECT_DIR")
    env.Append(
        CCFLAGS=[
            f"-ffile-prefix-map={project}=/fixture",
            f"-ffile-prefix-map={packages}=/platformio/packages",
            f"-ffile-prefix-map={framework}=/platformio/packages/framework-arduinoespressif32",
        ],
        LINKFLAGS=["-Wl,--strip-debug"],
    )
