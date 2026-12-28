from conan import ConanFile


class Importer(ConanFile):
    name = "importer"
    settings = "os", "arch", "build_type"

    def requirements(self):
        self.requires("libvpx/1.10.0@devolutions/stable")
