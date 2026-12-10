mako_version=1.4.3
mako_sha256=cd6537fe88d5fec315c55c2f8529bc4ce7a9a352ad7db3eeaa6a66e2dd4ec37a
markupsafe_version=3.0.4
markupsafe_sha256=2e9ad7dd851bf45fab9f75cbff4cb493fee9979e8d8c7c9c3ee119022518edd6
packaging_version=26.4
packaging_sha256=c4b671c41ddb9bf26e543c37723610d28fb6bf7affc4da17cf048d419d2c062a
pyyaml_version=6.0.4
pyyaml_sha256=e24bf71af8a432d7808fabff134d38dfe16d3cbb41f2873bb4b1e42422de0a1a

bramble_mako_tools() {
    py=$work/pyhost
    if [ ! -f "$py/.done-$mako_version-$markupsafe_version-$packaging_version-$pyyaml_version" ]; then
        rm -rf "$py" && mkdir -p "$py"
        bramble_fetch "$work" "mako-$mako_version.tar.gz" "$mako_sha256" \
            "https://files.pythonhosted.org/packages/source/m/mako/mako-$mako_version.tar.gz"
        bramble_fetch "$work" "markupsafe-$markupsafe_version.tar.gz" "$markupsafe_sha256" \
            "https://files.pythonhosted.org/packages/source/m/markupsafe/markupsafe-$markupsafe_version.tar.gz"
        bramble_fetch "$work" "packaging-$packaging_version.tar.gz" "$packaging_sha256" \
            "https://files.pythonhosted.org/packages/source/p/packaging/packaging-$packaging_version.tar.gz"
        bramble_fetch "$work" "pyyaml-$pyyaml_version.tar.gz" "$pyyaml_sha256" \
            "https://files.pythonhosted.org/packages/source/p/pyyaml/pyyaml-$pyyaml_version.tar.gz"
        cp -R "$work/mako-$mako_version/mako" "$py/"
        cp -R "$work/markupsafe-$markupsafe_version/src/markupsafe" "$py/"
        cp -R "$work/packaging-$packaging_version/src/packaging" "$py/"
        cp -R "$work/pyyaml-$pyyaml_version/lib/yaml" "$py/"
        touch "$py/.done-$mako_version-$markupsafe_version-$packaging_version-$pyyaml_version"
    fi
    PYTHONPATH=$py${PYTHONPATH:+:$PYTHONPATH}
    export PYTHONPATH
}
