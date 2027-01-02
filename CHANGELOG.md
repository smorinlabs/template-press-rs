# Changelog

## [8.0.0](https://github.com/smorinlabs/template-press-rs/compare/v7.1.2...v8.0.0) (2027-01-02)


### ⚠ BREAKING CHANGES

* In the library `template-press-core`, the public structs `Rules` and `ReceiptData` have a new field: `Rules.self_remove` and `ReceiptData.self_remove`. Code that builds one of them with a struct literal must set the field or use `..Default::default()`.
* `press rebrand` now removes press from the new project by default. It deletes the files and cuts the blocks that the template lists under `[self_remove]`, and then deletes `press/press-rules.toml` and its stubs. It refuses to start if the new project would still call press. To keep press in every new project, set `enabled = false` under `[self_remove]`. To keep it for one run, use `--keep-press`.

### Features

* check and apply press self-removal ([a4e2c15](https://github.com/smorinlabs/template-press-rs/commit/a4e2c15070ba33584a67d55163f848c2a2a9c68f))
* cut template-only blocks from text ([63d15cf](https://github.com/smorinlabs/template-press-rs/commit/63d15cf63e275144968c199398f0b5b02eba951a))
* find calls to a removed press ([7ca6dc5](https://github.com/smorinlabs/template-press-rs/commit/7ca6dc5f9dea8b258f0cde9190bdaa6a7c3facdf))
* parse the self_remove rules table ([96138fd](https://github.com/smorinlabs/template-press-rs/commit/96138fd47ba811d2910b1ebfa1deaa5f4b355d36))
* record self-removal in the receipt ([504c991](https://github.com/smorinlabs/template-press-rs/commit/504c99145931fb135d66ff01254f6ebadc6af328))
* rehearse self-removal in press verify ([aef8ed7](https://github.com/smorinlabs/template-press-rs/commit/aef8ed762dabcebcb4b1d00057815181e7b1afcf))
* remove press from new projects ([cc965d5](https://github.com/smorinlabs/template-press-rs/commit/cc965d52b40d4d02dbdf0ce0823551fcbed67401))
* warn of commands that may need press files ([1b3cfd9](https://github.com/smorinlabs/template-press-rs/commit/1b3cfd9cb1a2aa59670c1368b784a10697718fa1))


### Bug Fixes

* accept {package_name} in stub_file ([5604522](https://github.com/smorinlabs/template-press-rs/commit/5604522496ce0877c34a8d58151196a0b1be71d7))
* accept a press file that is already gone ([d1f3ab3](https://github.com/smorinlabs/template-press-rs/commit/d1f3ab3ed1d0c2bea35545030cc6a39835779011))
* build without the config feature again ([cc361f0](https://github.com/smorinlabs/template-press-rs/commit/cc361f08044f829c5cc4263e5942c8f466f5671e))
* check folders in default-members ([a2f1d71](https://github.com/smorinlabs/template-press-rs/commit/a2f1d7165c596ca5d6cba123e4b5a4ee5baca6f5))
* check names after press removes files ([74a37d8](https://github.com/smorinlabs/template-press-rs/commit/74a37d844183d24dfdd5ce2fe330ea2eedb4214b))
* check only listed files for reappearance ([2ebf414](https://github.com/smorinlabs/template-press-rs/commit/2ebf4149cd11308fd67e9675d4480df3ea19aadb))
* check the crates after the commands ran ([ffaeaba](https://github.com/smorinlabs/template-press-rs/commit/ffaeaba3cef93989cfc7fee4db2c842625e902ec))
* correct advice about removing press ([0a98fc1](https://github.com/smorinlabs/template-press-rs/commit/0a98fc133388275d2ac712266c09d7946a4def65))
* delete each stub only once ([90bbf1c](https://github.com/smorinlabs/template-press-rs/commit/90bbf1c95cfee8a68bf197787d5cd6981a01fd7b))
* explain a pattern on Windows ([dcdfb32](https://github.com/smorinlabs/template-press-rs/commit/dcdfb3249cd1ead2c4f3c3676c7310ad34c53ab9))
* explain paths that the new name makes collide ([668e77e](https://github.com/smorinlabs/template-press-rs/commit/668e77eedb85ed37eb11e3fc7dfb00b049587432))
* fail verify for a name that rules take away ([7cf4491](https://github.com/smorinlabs/template-press-rs/commit/7cf4491171839cb8df5e5cf9371f5b9325df24d1))
* find calls to press on Windows ([c947a98](https://github.com/smorinlabs/template-press-rs/commit/c947a9897dba9e876d41be4f5905c3afe90da704))
* find every documented way to run press ([3725100](https://github.com/smorinlabs/template-press-rs/commit/3725100bfd090fdd98af81dff24086caec53e87d))
* fit self-removal to the new rule checks ([cad0728](https://github.com/smorinlabs/template-press-rs/commit/cad0728f75aa2f6f91e09f9c6428b13fa0d8ee8d))
* follow Cargo when a rule deletes a crate ([59dbdc5](https://github.com/smorinlabs/template-press-rs/commit/59dbdc5b93b1ac4e322b4aa69a2121b25565f69f))
* keep `set -e` when only arguments change ([05ea321](https://github.com/smorinlabs/template-press-rs/commit/05ea32129b498728f0c3ac9730b2a0cb1aaac7df))
* keep a press file that changed during a run ([47dbf71](https://github.com/smorinlabs/template-press-rs/commit/47dbf718a84e205a86afae74d9c2bbaf41e84508))
* keep checks of crates inside the copy ([44f33e5](https://github.com/smorinlabs/template-press-rs/commit/44f33e53b27171a292aa9b2fbf5b98335a0e3fe5))
* keep comments when looking for deleted files ([597e869](https://github.com/smorinlabs/template-press-rs/commit/597e869b65f895d67c7c2df15661fd8f7693e248))
* keep ignore rules in private copies ([1d29bc9](https://github.com/smorinlabs/template-press-rs/commit/1d29bc97468e05afbe0ea25b5b2cb4571f397cda))
* keep the check for wrong crate names ([82ddbc4](https://github.com/smorinlabs/template-press-rs/commit/82ddbc4e7d6a40fed567a1de8987dff27f6aba9c))
* keep warnings after a quoted backslash ([7821982](https://github.com/smorinlabs/template-press-rs/commit/78219828e167934346801469a089604d914d2923))
* let a command drop a deleted crate ([33e42b0](https://github.com/smorinlabs/template-press-rs/commit/33e42b043372549975342546858adbe8d89a173e))
* match press commands as whole words ([a7394de](https://github.com/smorinlabs/template-press-rs/commit/a7394de6cd53627eddec91a08f8a66b575e89686))
* read escaped characters in command scripts ([c73d724](https://github.com/smorinlabs/template-press-rs/commit/c73d724a6b18afa4281b76a2839581ff0ccb9c58))
* read patches only from the root manifest ([cf38f1e](https://github.com/smorinlabs/template-press-rs/commit/cf38f1e5e73f3b939c6cbd88960cc9c8f699aedb))
* read shell arguments more exactly ([61ee996](https://github.com/smorinlabs/template-press-rs/commit/61ee996c5b9938cf23931b66e31adf1de6a4657d))
* refuse another spelling of a stub file ([11b70c1](https://github.com/smorinlabs/template-press-rs/commit/11b70c1b264c8c6f5cb5248bda1f15a066b292d5))
* refuse commands that need removed files ([b230831](https://github.com/smorinlabs/template-press-rs/commit/b230831b91f8a1a9204b930ecf11898b4bd9347c))
* refuse commands that reach removed files ([483363b](https://github.com/smorinlabs/template-press-rs/commit/483363b99b70a199ca56026b35817d2c0c707f40))
* refuse only scripts that surely fail ([3b1b244](https://github.com/smorinlabs/template-press-rs/commit/3b1b244efd3f0995921bb9908605f1d3ad31370d))
* report lost names of Cargo crates ([cd683fd](https://github.com/smorinlabs/template-press-rs/commit/cd683fd3885a4a5b05987b9cc102117a286eee2f))
* say that a new press needs --force ([76ce031](https://github.com/smorinlabs/template-press-rs/commit/76ce031d5e40fdfc36438901342d12779ceadc4e))
* say what to do about changed press files ([18085d1](https://github.com/smorinlabs/template-press-rs/commit/18085d14022abe6c77b74288d702834b7195974b))
* search UTF-16 text that a command writes ([526308c](https://github.com/smorinlabs/template-press-rs/commit/526308c1b36698800fce4543739a45429e9aa024))
* use one rule for scripts of both tables ([b2ee3a7](https://github.com/smorinlabs/template-press-rs/commit/b2ee3a7ee69dd9f2dbaaac6e429bd673cee70273))
* warn about a name that some presses lose ([1edd3e9](https://github.com/smorinlabs/template-press-rs/commit/1edd3e95f3b59fd42eac4da7062ee97d6bc7c64f))
* warn about a quoted folder before a pattern ([85a0d6e](https://github.com/smorinlabs/template-press-rs/commit/85a0d6e21a7e0352358c7358728899ba15ec4d67))
* warn about names that commands must write ([818f231](https://github.com/smorinlabs/template-press-rs/commit/818f231befa075c2515752d175dacbf2bb9d94f3))


### Documentation

* add project P06 ([42df7a1](https://github.com/smorinlabs/template-press-rs/commit/42df7a1f3a7713186c567c2d3f6cba92829f0945))
* close review gaps in self-removal design ([d159c79](https://github.com/smorinlabs/template-press-rs/commit/d159c792119859effebdafe75c7368bc20341ef2))
* correct how to restore a failed press ([9c0d1e6](https://github.com/smorinlabs/template-press-rs/commit/9c0d1e6a65d5cc1aa35576975fd6775e501f1200))
* describe the checks for deleted files ([ff4499b](https://github.com/smorinlabs/template-press-rs/commit/ff4499be6daa737e7ded5945429da0f0da514827))
* describe the limits for deleted files ([1f5ccac](https://github.com/smorinlabs/template-press-rs/commit/1f5ccac5362dc75316716b9d1feabcf65f271902))
* describe the new checks and their limits ([c4edacd](https://github.com/smorinlabs/template-press-rs/commit/c4edacd249191624c62ad90b78fb7531b6aee642))
* design self-removal for press rebrand ([5f79ca9](https://github.com/smorinlabs/template-press-rs/commit/5f79ca9d61edc6ab865e5ff9636f600e0e2baff2))
* explain press self-removal ([853c5fd](https://github.com/smorinlabs/template-press-rs/commit/853c5fdb890f57b25ad71761923f2f5d31c1346e))
* fit the self-removal plan to press 7.1.0 ([8732954](https://github.com/smorinlabs/template-press-rs/commit/87329542e0a3887010660195194380b5c0dd773c))
* fix a broken API documentation link ([98f8bd7](https://github.com/smorinlabs/template-press-rs/commit/98f8bd7b9507c77ae604b868170025792e6b7ad1))
* fix a signature in the plan ([cc765a1](https://github.com/smorinlabs/template-press-rs/commit/cc765a13089be74c8b6ed5e0d970c4829b0803be))
* list every known case in one table ([16b6372](https://github.com/smorinlabs/template-press-rs/commit/16b6372807f8e56ad3b27e7f4e481e642b890147))
* list the self-removal items in PORTING.md ([c730a39](https://github.com/smorinlabs/template-press-rs/commit/c730a390f8dbad9bfcb0a3a133d775e0b1ec2ac9))
* list where verify passes but press fails ([934c569](https://github.com/smorinlabs/template-press-rs/commit/934c569d2567106a279d3b7423f422d763abee73))
* make self-removal on by default ([8b9cfa2](https://github.com/smorinlabs/template-press-rs/commit/8b9cfa2728d433904017d3c69fe371836fa44f38))
* plan press self-removal ([a37f3d5](https://github.com/smorinlabs/template-press-rs/commit/a37f3d50c9cdc9d91f23455dba025236632bc439))
* record approval of the revised plan ([4a3e616](https://github.com/smorinlabs/template-press-rs/commit/4a3e616035f029166d531d4689323e0d395243d9))
* record the self-removal starting point ([30fff53](https://github.com/smorinlabs/template-press-rs/commit/30fff533e0d38da2c97dd0c1df0fbc5402e8157c))
* record the self-removal trials ([c820850](https://github.com/smorinlabs/template-press-rs/commit/c820850b78fe537018e65826b5f23d22e1e86697))
* revise self-removal plan after review ([3f3f5d6](https://github.com/smorinlabs/template-press-rs/commit/3f3f5d61f763cbd334d1ef59851868c814faf406))
* state limits and open decisions of self-removal ([1a88fc9](https://github.com/smorinlabs/template-press-rs/commit/1a88fc9b17f0d0bd0e48a2fdb0ebb118ceae12de))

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
