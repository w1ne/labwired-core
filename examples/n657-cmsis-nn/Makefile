# SPDX-License-Identifier: MIT
CC = arm-none-eabi-gcc
SRC = $(CMSIS_NN)/Source
.PHONY: all
all:
	$(CC) -mcpu=cortex-m55+nomve -mthumb -mfloat-abi=soft -Os -I$(CMSIS_NN)/Include \
	    -nostartfiles -Wl,-e,Reset_Handler,-Ttext=0x34180410,--section-start=.isr_vector=0x34180400 \
	    main.c $(SRC)/FullyConnectedFunctions/arm_fully_connected_s8.c \
	    $(SRC)/NNSupportFunctions/arm_nn_vec_mat_mult_t_s8.c -o inference.elf
