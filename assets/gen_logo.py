"""Regenerate assets/logo.png (512x512) from the shared rasteriser."""
import importlib.util, pathlib
spec = importlib.util.spec_from_file_location("base", pathlib.Path(__file__).with_name("gen_logo_base.py"))
base = importlib.util.module_from_spec(spec); spec.loader.exec_module(base)

rgba = base.render(512, supersample=4)
pathlib.Path('assets/logo.png').write_bytes(base.png_bytes(512, 512, rgba))
print("wrote assets/logo.png")
