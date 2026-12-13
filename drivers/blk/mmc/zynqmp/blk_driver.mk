#
# Copyright 2026, DornerWorks
#
# SPDX-License-Identifier: BSD-2-Clause
#
# Include this snippet in your project Makefile to build
# the ZynqMP SDHCI block driver.
#
# NOTES
#  Generates blk_driver.elf

ZYNQMP_BLK_DRIVER ?= rust

BLK_DRIVER_DIR := $(realpath $(dir $(lastword $(MAKEFILE_LIST))))
BLK_NEED_TIMER = 1

ifeq ($(ZYNQMP_BLK_DRIVER),rust)

BLK_CARGO_TARGET_SPEC ?= $(SDDF)/support/targets/$(ARCH)-sel4-microkit-minimal.json
BLK_CARGO_TARGET_DIR := $(abspath cargo_target)
BLK_CARGO_ARTIFACT_DIR := $(BLK_CARGO_TARGET_DIR)/artifacts
BLK_CARGO_ELF := ${BLK_CARGO_ARTIFACT_DIR}/blk_driver_zynqmp.elf

BLK_SDDF_INCLUDE_DIRS := $(abspath $(SDDF)/include):$(abspath $(SDDF)/include/microkit):$(abspath $(SDDF)/include/sddf/util/custom_libc)
ifeq ($(notdir $(firstword $(CC))),clang)
BLK_CLANG_RESOURCE_INCLUDE := $(shell $(CC) -print-resource-dir)/include
BLK_SDDF_INCLUDE_DIRS := $(BLK_SDDF_INCLUDE_DIRS):$(BLK_CLANG_RESOURCE_INCLUDE)
endif
BLK_CARGO_TARGET_ENV := $(subst -,_,$(basename $(notdir $(BLK_CARGO_TARGET_SPEC))))
BLK_SDDF_SYS_CFLAGS := -ffreestanding $(if $(TARGET),--target=$(TARGET))

BLK_CARGO_DOC ?= 0
BLK_CARGO_DOC_DIR := $(abspath ${BLK_DRIVER_DIR}/rust/target)

ifeq ($(wildcard $(BLK_CARGO_TARGET_SPEC)),)
$(error No Rust target spec for ARCH=$(ARCH): $(BLK_CARGO_TARGET_SPEC))
endif

.PHONY: blk_driver_cargo
blk_driver_cargo:
	SEL4_INCLUDE_DIRS=$(abspath ${BOARD_DIR}/include) \
	SDDF_INCLUDE_DIRS=$(BLK_SDDF_INCLUDE_DIRS) \
	CC_$(BLK_CARGO_TARGET_ENV)="$(CC)" \
	AR_$(BLK_CARGO_TARGET_ENV)="$(AR)" \
	CFLAGS_$(BLK_CARGO_TARGET_ENV)="$(BLK_SDDF_SYS_CFLAGS)" \
		cargo build --release \
			--target $(abspath $(BLK_CARGO_TARGET_SPEC)) \
			-Z json-target-spec \
			-Z build-std=core,alloc,compiler_builtins \
			-Z build-std-features=compiler-builtins-mem \
			-Z unstable-options \
			--artifact-dir ${BLK_CARGO_ARTIFACT_DIR} \
			--target-dir ${BLK_CARGO_TARGET_DIR} \
			--manifest-path ${BLK_DRIVER_DIR}/rust/blk_driver/Cargo.toml
ifeq ($(BLK_CARGO_DOC),1)
	SEL4_INCLUDE_DIRS=$(abspath ${BOARD_DIR}/include) \
	SDDF_INCLUDE_DIRS=$(BLK_SDDF_INCLUDE_DIRS) \
	CC_$(BLK_CARGO_TARGET_ENV)="$(CC)" \
	AR_$(BLK_CARGO_TARGET_ENV)="$(AR)" \
	CFLAGS_$(BLK_CARGO_TARGET_ENV)="$(BLK_SDDF_SYS_CFLAGS)" \
		cargo doc \
			--target $(abspath $(BLK_CARGO_TARGET_SPEC)) \
			-Z json-target-spec \
			-Z build-std=core,alloc,compiler_builtins \
			-Z build-std-features=compiler-builtins-mem \
			-Z unstable-options \
			--target-dir ${BLK_CARGO_TARGET_DIR} \
			--manifest-path ${BLK_DRIVER_DIR}/rust/blk_driver/Cargo.toml \
			--open
endif

blk_driver.elf: blk_driver_cargo
	cmp -s ${BLK_CARGO_ELF} $@ || cp ${BLK_CARGO_ELF} $@

clobber::
	rm -rf $(BLK_CARGO_TARGET_DIR)

else
$(error ZYNQMP_BLK_DRIVER must be rust, not '$(ZYNQMP_BLK_DRIVER)')
endif
