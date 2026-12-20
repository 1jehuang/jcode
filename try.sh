#!/bin/bash
# try.sh tag dir yaw pitch -> $JCODE_SCRATCH_DIR/m/png/tag_y_p.png
t=$1; d=$2; y=$3; p=$4; G=~/jcode-glyphs; cd $G
m=_t_$t; mkdir -p meshes/$m; obj=$(ls $d/*.obj|head -1)
if [ ! -f sdf/$m.f32 ]; then cp -r $d/* meshes/$m/; b=$(basename $obj .obj); for e in obj mtl; do [ -f meshes/$m/$b.$e ] && mv meshes/$m/$b.$e meshes/$m/$m.$e; done; sed -i "s/^mtllib .*/mtllib $m.mtl/" meshes/$m/$m.obj; tools/bake meshes/$m/$m.obj sdf/$m.f32 >/dev/null 2>&1 || echo bakefail; fi
.venv/bin/python tools/vector_ink.py x $m --mesh $m --yaw $y --pitch $p --res 512 >/dev/null 2>&1 || echo inkfail
mkdir -p $JCODE_SCRATCH_DIR/m/png; rsvg-convert -w 160 -h 160 -b white vector/$m.svg -o $JCODE_SCRATCH_DIR/m/png/${t}_${y}_$p.png; rm -f vector/$m.svg vector/$m.json
