# Changelog

## [7.1.2](https://github.com/smorinlabs/template-press-rs/compare/v7.1.1...v7.1.2) (2027-01-02)


### Bug Fixes

* accept generated names and folders again ([22a8fff](https://github.com/smorinlabs/template-press-rs/commit/22a8fff0fd9e16d658e3e3733fb0799e61dd578c))
* **rebrand:** check generated folder names before writing ([51d7f58](https://github.com/smorinlabs/template-press-rs/commit/51d7f5832502a9c2c40a8faf6deee52cfdb8b3ac))
* **rebrand:** stop if files change while press reads ([5953873](https://github.com/smorinlabs/template-press-rs/commit/59538732776210d47e0659af481a13c01d00490f)), closes [#68](https://github.com/smorinlabs/template-press-rs/issues/68)

## [7.1.1](https://github.com/smorinlabs/template-press-rs/compare/v7.1.0...v7.1.1) (2027-01-02)


### Bug Fixes

* allow only failures that commands can repair ([1afed4e](https://github.com/smorinlabs/template-press-rs/commit/1afed4e91b081d3de9cb6a7abe15a201c8fd7abc))
* check the rules in pressed projects too ([443a08b](https://github.com/smorinlabs/template-press-rs/commit/443a08bfe09684332d89ef193ddb64db63811aec))
* close the remaining gaps in press verify ([e1fad7a](https://github.com/smorinlabs/template-press-rs/commit/e1fad7af541f7fc819d86a335d50aaa75b977934))
* fail verify on rule paths that a press changes ([956a654](https://github.com/smorinlabs/template-press-rs/commit/956a6548629de582741c9f4b69e162e0a041b08c))
* make press verify agree on more leftovers ([8cdd722](https://github.com/smorinlabs/template-press-rs/commit/8cdd722cbf2105a020f9078225a422dd69abac04))
* protect press files from rule placeholders ([250af40](https://github.com/smorinlabs/template-press-rs/commit/250af4055d712a7f8ddb4d70b8bc37747076faca))
* **rebrand:** ignore git activity that changes nothing ([0834ec7](https://github.com/smorinlabs/template-press-rs/commit/0834ec7780c7906912a8b181c78cc734b519fe75)), closes [#68](https://github.com/smorinlabs/template-press-rs/issues/68)
* refuse a missing name before writing ([1ac1b5c](https://github.com/smorinlabs/template-press-rs/commit/1ac1b5c2df75609e2e5c54a3922f21a9cb7cdbc8))
* refuse broken rules and submodules early ([27005c7](https://github.com/smorinlabs/template-press-rs/commit/27005c7b964c534a826db8d33f52dbb40a11188f))
* refuse names and rules that cannot be pressed ([dbd756c](https://github.com/smorinlabs/template-press-rs/commit/dbd756c2bef918fe684a0c60584625fe830d8762))
* refuse unusable rules before writing ([7154957](https://github.com/smorinlabs/template-press-rs/commit/7154957f776552ba567adc2b8bb8542e3492b31a))
* search UTF-16 files for old names ([669d4dc](https://github.com/smorinlabs/template-press-rs/commit/669d4dc1c91848364daa8600a73544027c0df05e))
* set modes in private copies without links ([285e4d0](https://github.com/smorinlabs/template-press-rs/commit/285e4d01a3c67a8f052f479c7ff64e8a86d6f388))
* suggest a crate table only where it can work ([75f8f62](https://github.com/smorinlabs/template-press-rs/commit/75f8f625431f1f12404c7ab8238f5fd5f7941168)), closes [#67](https://github.com/smorinlabs/template-press-rs/issues/67)


### Documentation

* describe the remaining press verify fixes ([5e1dd42](https://github.com/smorinlabs/template-press-rs/commit/5e1dd428cbd2904cbdc9c189df2e39cfd6edd21b))
* explain when a rule path only warns ([596e1e5](https://github.com/smorinlabs/template-press-rs/commit/596e1e5c20512d2e0120d2e24fa23b6212e6a7d6))

## [7.1.0](https://github.com/smorinlabs/template-press-rs/compare/v7.0.2...v7.1.0) (2027-01-02)


### Features

* check rules and list skipped work in verify ([ba908d6](https://github.com/smorinlabs/template-press-rs/commit/ba908d61012784c5c4695a75ea7c997c1e6fc0fc))
* refuse names that cannot work before writing ([601da50](https://github.com/smorinlabs/template-press-rs/commit/601da50a501b90fd3cf85acaa2e376738b19fc21))


### Bug Fixes

* accept new names with an npm scope ([e264490](https://github.com/smorinlabs/template-press-rs/commit/e26449063d6b57905bbf0c428ff8edb3d020f9c4))
* accept replaced text only where its rule writes ([678783a](https://github.com/smorinlabs/template-press-rs/commit/678783aa1c1eb73a6ea6582b812e6dfd70bb26de))
* accept rule files not yet added to Git ([e95e002](https://github.com/smorinlabs/template-press-rs/commit/e95e00226728c6f945b179b6c93fe7532690402a))
* check the target of a link for replaced text ([b5606ef](https://github.com/smorinlabs/template-press-rs/commit/b5606ef28beec84f687f79a7a6fb40731bf105e8))
* close three gaps in the old name search ([deed1f7](https://github.com/smorinlabs/template-press-rs/commit/deed1f7c5629a63c9051e458c7d0fb0288d8b393))
* judge the trial press more exactly ([65c71cc](https://github.com/smorinlabs/template-press-rs/commit/65c71ccc518e38862dd6b13ef3741ca0d4a2b116))
* list skipped files with --quiet and renames ([41c9773](https://github.com/smorinlabs/template-press-rs/commit/41c9773824181e0934362813d90c98f1c01bc4d5))
* never accept replaced text in an outside link ([21ea17d](https://github.com/smorinlabs/template-press-rs/commit/21ea17d7a38f0141d0fd00bb83c6312f9df023c9))
* say when the folder blocks every new name ([12c9843](https://github.com/smorinlabs/template-press-rs/commit/12c98434726601d2a32325b5af581877419a9b26))
* search pressed projects for the old names ([11f6b53](https://github.com/smorinlabs/template-press-rs/commit/11f6b5343ce8cbc73158f8cc97824866cb3f3560))


### Documentation

* audit what press verify checks and misses ([ba52ffc](https://github.com/smorinlabs/template-press-rs/commit/ba52ffccdac541f69a542d781e487b4196e71e8f))
* correct the press verify audit after review ([91971aa](https://github.com/smorinlabs/template-press-rs/commit/91971aa70fd5400bb89c0b1b004d5a6e291d38dd))

## [7.0.2](https://github.com/smorinlabs/template-press-rs/compare/v7.0.1...v7.0.2) (2027-01-01)


### Documentation

* **release:** describe the npm check before uploads ([e671fd7](https://github.com/smorinlabs/template-press-rs/commit/e671fd7c50a9fdb4681aa0e5a9dacb3204fbc612))
* **release:** describe the npm check before uploads ([3314774](https://github.com/smorinlabs/template-press-rs/commit/3314774f103feaa81e101b5efe54682a2b2a6412))
* **release:** say the check protects npm only ([8d3803a](https://github.com/smorinlabs/template-press-rs/commit/8d3803ab3ed75e2fad09d66fe3803cd2704b1972))

## [7.0.1](https://github.com/smorinlabs/template-press-rs/compare/v7.0.0...v7.0.1) (2027-01-01)


### Bug Fixes

* drop the redundant homepage field from the crates ([58fa301](https://github.com/smorinlabs/template-press-rs/commit/58fa301396261bbcbd21f08a4667b54f371c3d4e))
* point the homepage link at the repository ([c9530d3](https://github.com/smorinlabs/template-press-rs/commit/c9530d31a235d616ccd15001b8d0af85da386140))
* point the homepage link at the repository ([1ff834d](https://github.com/smorinlabs/template-press-rs/commit/1ff834d5a22a84a862e4816335af9c1daae99104))

## [7.0.0](https://github.com/smorinlabs/template-press-rs/compare/v6.1.0...v7.0.0) (2027-01-01)


### ⚠ BREAKING CHANGES

* The project, config, and diagnostics commands are gone, and so are --token-file, --no-input, --copy, --no-pager, --output-file, and --no-clobber. --output and --json work only on verify and version. Errors no longer carry RSLB codes, and exit codes 3, 4, and 5 are no longer used. The libraries no longer export the sample project, HTTP, credential, and settings APIs or the http, keychain, and mock features.

### Features

* remove the starter sample app ([31510ec](https://github.com/smorinlabs/template-press-rs/commit/31510ecda98c7a04dbef114a6458c91b70f4d61c))


### Bug Fixes

* **deps:** update zbus for RUSTSEC-2026-0752 ([064dcc8](https://github.com/smorinlabs/template-press-rs/commit/064dcc81537aaeb49485863c2d57180beecd9823))
* **deps:** update zbus for RUSTSEC-2026-0752 ([00cdcfb](https://github.com/smorinlabs/template-press-rs/commit/00cdcfbd14a83466cd6fe81405b1b150d209c771))
* honor color options in every error ([9d7426f](https://github.com/smorinlabs/template-press-rs/commit/9d7426fd7e3592f6102972f40eecb178a6534934))


### Documentation

* correct README setup steps and exit codes ([9d87060](https://github.com/smorinlabs/template-press-rs/commit/9d87060ea859d1f72e3edfc5a9b80cfcdacfbbda))
* correct the quick start for copied templates ([27b8b73](https://github.com/smorinlabs/template-press-rs/commit/27b8b73b57d33e8156e012ad85b09aa2072d069e))
* rewrite README for the second generation ([70833f2](https://github.com/smorinlabs/template-press-rs/commit/70833f21c10f0d41c4c7890fc83243c8295cf7a7))
* rewrite README for the second generation ([a97750d](https://github.com/smorinlabs/template-press-rs/commit/a97750de6dbdcd837f075a76a0e7730593643d04))
* show cargo_names in the source file example ([ade6e13](https://github.com/smorinlabs/template-press-rs/commit/ade6e13451da77355e114cb8615e3e66a84089d3))
* show working Rust answers in the README ([e9a38cf](https://github.com/smorinlabs/template-press-rs/commit/e9a38cf148065edd81fae43ef32fa7f92cfe021b))

## [6.1.0](https://github.com/smorinlabs/template-press-rs/compare/v6.0.2...v6.1.0) (2026-12-31)


### Features

* ship press for Linux ARM64 ([480c805](https://github.com/smorinlabs/template-press-rs/commit/480c805ffb1d40a9812358642216932d787da94f))
* ship press for Linux ARM64 ([604c428](https://github.com/smorinlabs/template-press-rs/commit/604c42803ad9fac03892c6e00e93f9c05000ab64))


### Bug Fixes

* build the ARM64 glibc wheel natively ([7c29b46](https://github.com/smorinlabs/template-press-rs/commit/7c29b46b3ed872668c2293ec546a4bcc32f7d23b))


### Documentation

* fix npm reference in rendered release guide ([2120bd8](https://github.com/smorinlabs/template-press-rs/commit/2120bd820759a20a84e3c92639e432d5a637f40b))

## [6.0.2](https://github.com/smorinlabs/template-press-rs/compare/v6.0.1...v6.0.2) (2026-12-31)


### Documentation

* **release:** list later release approvals ([71bef31](https://github.com/smorinlabs/template-press-rs/commit/71bef310bb54f4636f3d6b0a32608e25ad92e5a8))
* **release:** list later release approvals ([9c2d288](https://github.com/smorinlabs/template-press-rs/commit/9c2d28845f5d02c2041e7bb53f6e804bd6e7cdca))
* **release:** mark first-release steps completed ([7474e1c](https://github.com/smorinlabs/template-press-rs/commit/7474e1c5eabe83ae8613b5cefcbbdbde0111d547))

## [6.0.1](https://github.com/smorinlabs/template-press-rs/compare/v6.0.0...v6.0.1) (2026-12-31)


### Bug Fixes

* **ci:** repair the tag-only release jobs ([c41c220](https://github.com/smorinlabs/template-press-rs/commit/c41c220d1330718a380db4edbb459e9fb6acfbb5))
* **ci:** repair the tag-only release jobs ([6e49f11](https://github.com/smorinlabs/template-press-rs/commit/6e49f111f7c9dbd8a2880b608617a92f31550766))

## 6.0.0 (2026-12-30)


### Features

* add diff-scoped selective testing ([3322d29](https://github.com/smorinlabs/template-press-rs/commit/3322d2921a4ded961f00d6f79230bd02f2b24c34))
* add diff-scoped selective testing ([0096381](https://github.com/smorinlabs/template-press-rs/commit/00963817191a4338a5321cc6524fd2373b1bba9e))
* add M7 acceptance, opts, and benchmarks ([1c6526f](https://github.com/smorinlabs/template-press-rs/commit/1c6526f9f467ca3adf8c2474148d9ab0dce66179))
* add M7 acceptance, opts, and benchmarks ([1269f57](https://github.com/smorinlabs/template-press-rs/commit/1269f5713ce4b625b3dbc8d7607a73f18e50f8cc))
* add native Windows support and CI ([430fd60](https://github.com/smorinlabs/template-press-rs/commit/430fd60fb8bce1813c35f12dd2a9039a3d98f4f9))
* add native Windows support and CI ([092b366](https://github.com/smorinlabs/template-press-rs/commit/092b36637a5901950b5bf18183ed9efd52fbc926))
* **cli:** rename crates and binary to press ([006009d](https://github.com/smorinlabs/template-press-rs/commit/006009d07cb51a4d9f1215b922804136e7cb2d54))
* **cli:** rename crates and binary to press ([5f0a567](https://github.com/smorinlabs/template-press-rs/commit/5f0a56762708dca5c6e2686224906d11db568283))
* port Cargo and generated client checks ([9105e0b](https://github.com/smorinlabs/template-press-rs/commit/9105e0bc2c621adaa81c4d2f33fbaf08130c2b7e))
* port M1 core rebrand primitives ([7e72112](https://github.com/smorinlabs/template-press-rs/commit/7e7211258fd39d81448a1dca2e0e00809d8eb586))
* port M1 core rebrand primitives ([59b803b](https://github.com/smorinlabs/template-press-rs/commit/59b803b97d00c9f6c300bb933bdb544866a16452))
* port M2 config, rules, manifests, inventory ([651406c](https://github.com/smorinlabs/template-press-rs/commit/651406c0b9ceba11e15166714b849e0ba3f9d510))
* port M2 config, rules, manifests, inventory ([f8535c5](https://github.com/smorinlabs/template-press-rs/commit/f8535c5b314147a8cf56307fdab2823dc76d35f0))
* port M3 rust_text, pipeline, substitutions ([0fd6b38](https://github.com/smorinlabs/template-press-rs/commit/0fd6b38f68e19b238c8138541a01c2d55221a905))
* port M3 rust_text, pipeline, substitutions ([5be6058](https://github.com/smorinlabs/template-press-rs/commit/5be6058b3b744a0d7e8f8cf3d6510ec023f94871))
* port M4 engine, receipt, regen, remove ([2fe25b4](https://github.com/smorinlabs/template-press-rs/commit/2fe25b42967861870a454160dd6a1c2aea37f2ff))
* port M4 engine, receipt, regen, reset, remove, clean ([0d0a0d5](https://github.com/smorinlabs/template-press-rs/commit/0d0a0d50f7cc19d226fb5e33d9feff98e46c2f2c))
* port M5 discovery, verifier, doctor, tools ([dbd530c](https://github.com/smorinlabs/template-press-rs/commit/dbd530c9d10a573069879bd4f754b082c28218b8))
* port M5 discovery, verifier, doctor, tools ([25ea3aa](https://github.com/smorinlabs/template-press-rs/commit/25ea3aaa3fb378797d72311fbeb5656b09e1ba69))
* port M6 CLI commands and parity suite ([3cffe55](https://github.com/smorinlabs/template-press-rs/commit/3cffe553bb0358aadc4e255abf48d5b33fd21aca))
* port M6 CLI commands and parity suite ([1c80bad](https://github.com/smorinlabs/template-press-rs/commit/1c80bad676c8ed216b83c139fd69bc3fc02cc1a2))
* **release:** add PyPI and npm publishing ([f169239](https://github.com/smorinlabs/template-press-rs/commit/f1692395e929341f7e12f6d3f1de09f20e040a16))
* **release:** add PyPI and npm publishing ([2696583](https://github.com/smorinlabs/template-press-rs/commit/269658338fee7af6620b184dec0c7895e75e16e8))


### Bug Fixes

* address PR [#9](https://github.com/smorinlabs/template-press-rs/issues/9) review findings ([e19e357](https://github.com/smorinlabs/template-press-rs/commit/e19e357d266c67ca97df8d98a83977bf931e469b))
* avoid cmd.exe quote escaping in R1b test ([711c11b](https://github.com/smorinlabs/template-press-rs/commit/711c11b9117ec8471e052a4b265de18e3eff519c))
* check generated paths before rebranding ([1ec516b](https://github.com/smorinlabs/template-press-rs/commit/1ec516b0941ad2dccb9ef1405c90c78b02f8dad4))
* **ci:** avoid ARG_MAX overflow in press-verify ([b01a33d](https://github.com/smorinlabs/template-press-rs/commit/b01a33de2b7ebc5372d9f8af746d31715579716f))
* **ci:** treat toJSON(secrets) as key use ([dab58ec](https://github.com/smorinlabs/template-press-rs/commit/dab58eced6d6a02dfc19aa0b799346232b4f62d5))
* **deps:** update zbus for RUSTSEC-2026-0740 ([50e86d7](https://github.com/smorinlabs/template-press-rs/commit/50e86d78a95b4fcba4eae073de6b58f842de42ad))
* gate Unix-only pager/mode tests in CLI suite ([12f50f5](https://github.com/smorinlabs/template-press-rs/commit/12f50f5b826d229b47badbecf39f1665ffed4c1b))
* harden Windows env, symlink, and path checks ([1492d29](https://github.com/smorinlabs/template-press-rs/commit/1492d293080943007bc71c44b93262d7c9abe3e9))
* keep live file checks and durable saves ([d66d763](https://github.com/smorinlabs/template-press-rs/commit/d66d763a4b7298f2684c661bec94ac38e05bc960))
* **muse:** allow retired contributor replay ([aeb6032](https://github.com/smorinlabs/template-press-rs/commit/aeb6032a7c6f036498abe290bbb6555bfa8d12ae))
* raise Windows acceptance nextest timeout ([3f18865](https://github.com/smorinlabs/template-press-rs/commit/3f188654b8d2e0ce61d229f6427a20b13b3151ac))
* **rebrand:** preserve substring rows on dedup ([e81727e](https://github.com/smorinlabs/template-press-rs/commit/e81727e02d60454ea4eba5942827f0168a10edbe))
* **rebrand:** preserve substring rows on dedup ([1979a59](https://github.com/smorinlabs/template-press-rs/commit/1979a5932f61854078defcc67c28359a4b3480e7))
* **release:** tag npm prereleases and document bootstrap ([676927e](https://github.com/smorinlabs/template-press-rs/commit/676927e3cedd8aed8e7647db3e673c5e4cd953ab))
* resolve Windows path, CRLF, and test parity ([9af757a](https://github.com/smorinlabs/template-press-rs/commit/9af757a43d3ae3c5e7721ccfd72071f05e53e3fd))


### Performance Improvements

* **ci:** cut snapshot git spawns and cache saves ([48aa098](https://github.com/smorinlabs/template-press-rs/commit/48aa098c68d50bc860691cb98ddee312cad7b6f5))
* **ci:** overlap windows i/o waits in nextest ([4c1bde4](https://github.com/smorinlabs/template-press-rs/commit/4c1bde4ac5f81ac746ed3bdeb3235e11b592c99c))
* **ci:** skip building unused contract binaries ([90e1dc3](https://github.com/smorinlabs/template-press-rs/commit/90e1dc3f4caa145a55ecd8da95eca868b6a7cf6f))
* **ci:** speed up local and github actions ci ([9b99311](https://github.com/smorinlabs/template-press-rs/commit/9b99311a98763812761805f58f914cc655362e4b))
* **ci:** speed up local and github actions ci ([ce874e1](https://github.com/smorinlabs/template-press-rs/commit/ce874e15f9eb062d29c68ae450ae0315d5836d13))


### Documentation

* prepare the first Rust release ([cca4474](https://github.com/smorinlabs/template-press-rs/commit/cca44746d88e44fd021ba7d8ec3f6c0b2ff73213))


### Miscellaneous Chores

* request TemplatePress 6.0.0 ([ed39913](https://github.com/smorinlabs/template-press-rs/commit/ed399130d28abf1742da3de668d2d0dc8a79a06f))

## Changelog

All notable changes to this project will be documented in this file.
