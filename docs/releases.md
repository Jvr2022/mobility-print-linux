<h1 align="center">Packaging and releases</h1>

<p align="center">Build the installers, publish a GitHub release, and submit the Arch package.</p>

<p align="center">
  <a href="README.md">Docs home</a>
  ·
  <a href="#build-the-installers">Build installers</a>
  ·
  <a href="#submit-to-the-aur">AUR submission</a>
</p>

The Arch recipe downloads the source from GitHub Releases. Publish the release and its source asset before submitting the recipe to the AUR.

## Prepare a version

1. Set the version in [Cargo.toml](../Cargo.toml) and the [Arch recipe](../packaging/arch/PKGBUILD). Update [Cargo.lock](../Cargo.lock) and the package revisions as needed.
2. Commit the source. With Git 2.40 or newer and gzip, run `packaging/source-archive.sh dist` from the repository root.
3. Put the output of `sha256sum dist/mobility-print-linux-0.1.0.tar.gz` in the recipe's `sha256sums` array and regenerate the metadata.

   ```sh
   (cd packaging/arch && makepkg --printsrcinfo > .SRCINFO)
   ```

4. Commit the metadata and tag the release commit. Generate the archive from the tag and verify that the digest matches the recipe. The archive uses fixed timestamps and excludes `packaging/arch`, so committing the checksum leaves the archive reproducible.

## Build the installers

Run the matching build from the repository root. The current installers are for x86-64.

### Arch Linux

Use an Arch environment with `base-devel`, Git, and gzip. Run `makepkg` as a regular user.

```sh
archive=$(packaging/source-archive.sh dist v0.1.0)
build_dir=$(mktemp -d)
cp packaging/arch/PKGBUILD "$archive" "$build_dir/"
(cd "$build_dir" && makepkg --syncdeps)
cp "$build_dir"/*.pkg.tar.zst dist/
```

### Debian 12 and 13

Use the Debian 12 container to build a package for both Debian versions.

```sh
mkdir -p dist
docker build -t mobility-print-debian packaging/debian
docker run --rm --user "$(id -u):$(id -g)" \
  -v "$PWD:/src:ro" -v "$PWD/dist:/out" \
  mobility-print-debian packaging/debian/build.sh /out
```

After building both installers and the source archive, generate and verify the checksum file.

```sh
cd dist
sha256sum mobility-print-linux-0.1.0.tar.gz \
  mobility-print-linux-0.1.0-1-x86_64.pkg.tar.zst \
  mobility-print-linux_0.1.0-1_amd64.deb > SHA256SUMS
sha256sum -c SHA256SUMS
```

## Publish to GitHub

Push the release commit and its tag to `Jvr2022/mobility-print-linux`. The [release workflow](../.github/workflows/release.yml) builds the four release files and exports the AUR submission files as a separate workflow artifact.

Verify the files with `sha256sum -c SHA256SUMS`, then attach the two installers, the generated source archive, and `SHA256SUMS` to the GitHub Release. Upload `mobility-print-linux-0.1.0.tar.gz` as an explicit asset. GitHub generates its automatic source downloads separately, with a different checksum.

## Submit to the AUR

After the GitHub release is public, use an Arch environment and an AUR account with an SSH key. Use the `mobility-print-linux-v0.1.0-aur` workflow artifact or copy the same three files from `packaging/arch` into a fresh AUR checkout. Verify the download before submitting.

```sh
git clone ssh://aur@aur.archlinux.org/mobility-print-linux.git mobility-print-aur
cp packaging/arch/PKGBUILD packaging/arch/.SRCINFO packaging/arch/LICENSE mobility-print-aur/
cd mobility-print-aur
makepkg --verifysource
makepkg --syncdeps
```

After the build succeeds, commit the recipe, generated metadata, and recipe license. Push the commit to the AUR's `master` branch.

```sh
git add PKGBUILD .SRCINFO LICENSE
git commit -m "Package mobility-print-linux 0.1.0"
git push origin HEAD:master
```

Regenerate `.SRCINFO` when you update the recipe. [AUR submission guidelines](https://wiki.archlinux.org/title/AUR_submission_guidelines)
