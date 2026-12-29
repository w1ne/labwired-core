// SPDX-License-Identifier: MIT
// Bare-metal CDC ACM + vendor-defined HID using STM32CubeL4's PCD.
#include "stm32l4xx_hal.h"

#define STATUS (*(volatile uint32_t *)0x20008000u)
#define CHECK(x) do { if (!(x)) { STATUS = 0x8000 | __LINE__; for (;;) {} } } while (0)
static PCD_HandleTypeDef usb;
static uint8_t device[] = {18,1,0,2,0xef,2,1,64,0x01,0x12,0x76,0x04,0,1,0,0,0,1};
static uint8_t report[] = {
    6,0,0xff, 9,1, 0xa1,1, 0x15,0, 0x26,0xff,0, 0x75,8, 0x95,4, 9,2, 0x81,2, 0xc0
};
static uint8_t config[] = {
    9,2,100,0,3,1,0,0x80,50,
    8,11,0,2,2,2,1,0,
    9,4,0,0,1,2,2,1,0,
    5,0x24,0,0x10,1, 5,0x24,1,0,1, 4,0x24,2,2, 5,0x24,6,0,1,
    7,5,0x82,3,8,0,16,
    9,4,1,0,2,10,0,0,0,
    7,5,1,2,64,0,0, 7,5,0x81,2,64,0,0,
    9,4,2,0,1,3,0,0,0,
    9,0x21,0x11,1,0,1,0x22,sizeof(report),0,
    7,5,0x83,3,4,0,1
};
_Static_assert(sizeof(config)==100,"configuration length");
static uint8_t *next, data[64], line[8], hid[4] = {1,2,3,4};
static uint16_t left;
static unsigned sessions, sent;
static int coding;
uint32_t HAL_RCC_GetHCLKFreq(void) { return 4000000; }
void HAL_Delay(uint32_t ms) { while (ms--) __NOP(); }
void HAL_PCD_ResetCallback(PCD_HandleTypeDef *h) {
    STATUS = 2;
    left = sent = coding = 0;
    HAL_PCD_EP_Open(h,0,64,EP_TYPE_CTRL);
    HAL_PCD_EP_Open(h,0x80,64,EP_TYPE_CTRL);
}
static void send_control(void) {
    unsigned n = left < 64 ? left : 64;
    CHECK(HAL_PCD_EP_Transmit(&usb,0x80,next,n) == HAL_OK);
    if (n) next += n;
    left -= n;
}
void HAL_PCD_SetupStageCallback(PCD_HandleTypeDef *h) {
    uint8_t *s = (uint8_t *)h->Setup;
    unsigned length = s[6] | (s[7]<<8);
    STATUS = 0x100 | s[1];
    left = 0;
    if (s[1] == 6) {
        if (s[3] == 1) { next = device; left = sizeof(device); }
        else if (s[3] == 2) { next = config; left = sizeof(config); }
        else if (s[3] == 0x22 && s[4] == 2) { next = report; left = sizeof(report); }
        else { HAL_PCD_EP_SetStall(h,0x80); return; }
        if (left > length) left = length;
        HAL_PCD_EP_Receive(h,0,data,0);
    } else if (s[1] == 5) {
        HAL_PCD_SetAddress(h,s[2]);
    } else if (s[1] == 9) {
        HAL_PCD_EP_Open(h,1,64,EP_TYPE_BULK);
        HAL_PCD_EP_Open(h,0x81,64,EP_TYPE_BULK);
        HAL_PCD_EP_Open(h,0x82,8,EP_TYPE_INTR);
        HAL_PCD_EP_Open(h,0x83,4,EP_TYPE_INTR);
    } else if (s[1] == 0x20 && length == 7) {
        coding = 1;
        HAL_PCD_EP_Receive(h,0,line,7);
        return;
    } else if (s[1] == 0x22 && (s[2]&1)) {
        HAL_PCD_EP_Receive(h,1,data,64);
    } else { HAL_PCD_EP_SetStall(h,0x80); return; }
    send_control();
}
void HAL_PCD_DataOutStageCallback(PCD_HandleTypeDef *h, uint8_t ep) {
    if (ep == 0 && coding) {
        CHECK(line[1] == 0xc2 && line[2] == 1 && line[6] == 8);
        coding = 0;
        send_control();
    } else if (ep == 1) {
        CHECK(HAL_PCD_EP_GetRxCount(h,1) == 5);
        HAL_PCD_EP_Transmit(h,0x81,data,5);
    }
}
void HAL_PCD_DataInStageCallback(PCD_HandleTypeDef *h, uint8_t ep) {
    if (ep == 0 && left) send_control();
    if (ep == 1) HAL_PCD_EP_Transmit(h,0x83,hid,sizeof(hid));
    if (ep == 3) sent = 1;
}
int main(void) {
    STATUS = 1;
    usb.Instance = USB_OTG_FS;
    usb.Init.dev_endpoints = 6;
    usb.Init.speed = PCD_SPEED_FULL;
    usb.Init.phy_itface = PCD_PHY_EMBEDDED;
    CHECK(HAL_PCD_Init(&usb) == HAL_OK);
    HAL_PCDEx_SetRxFiFo(&usb,128);
    HAL_PCDEx_SetTxFiFo(&usb,0,64);
    HAL_PCDEx_SetTxFiFo(&usb,1,64);
    HAL_PCDEx_SetTxFiFo(&usb,2,16);
    HAL_PCDEx_SetTxFiFo(&usb,3,32);
    CHECK(HAL_PCD_Start(&usb) == HAL_OK);
    while (sessions < 2) {
        HAL_PCD_IRQHandler(&usb);
        if (sent) {
            sent = 0;
            ++sessions;
            HAL_PCD_DevDisconnect(&usb);
            if (sessions == 1) HAL_PCD_DevConnect(&usb);
        }
    }
    STATUS = 0x600d;
    return 0;
}
