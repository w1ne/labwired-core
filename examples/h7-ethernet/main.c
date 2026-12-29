// SPDX-License-Identifier: MIT
#include "stm32h7xx_hal.h"
#include "lwip/init.h"
#include "lwip/timeouts.h"
#include "lwip/dhcp.h"
#include "lwip/raw.h"
#include "lwip/inet_chksum.h"
#include "lwip/etharp.h"
#include "lwip/udp.h"
#include "lwip/tcp.h"
#include "lwip/apps/mqtt.h"
#include "netif/ethernet.h"
#include <string.h>

#define STATUS (*(volatile uint32_t *)0x2001f000u)
#define CHECK(x) do { if (!(x)) { STATUS = 0x8000 | __LINE__; for (;;) {} } } while (0)
#define DMA __attribute__((section(".dma"), aligned(32)))
static ETH_DMADescTypeDef tx[ETH_TX_DESC_CNT] DMA, rx[ETH_RX_DESC_CNT] DMA;
static uint8_t buffers[ETH_RX_DESC_CNT][1536] DMA, packet[1536] DMA;
static ETH_HandleTypeDef eth;
static struct netif nic;
static ip_addr_t server;
static uint16_t received;
static unsigned echoes;
static uint32_t now;
uint32_t sys_now(void) { return now; }
static uint8_t mac[6] = {2,0,0,0,0,1};

uint32_t HAL_GetTick(void) { static uint32_t t; return ++t; }
uint32_t HAL_RCC_GetHCLKFreq(void) { return 64000000; }
void HAL_ETH_MspInit(ETH_HandleTypeDef *h) {
    __HAL_RCC_ETH1MAC_CLK_ENABLE();
    __HAL_RCC_ETH1TX_CLK_ENABLE();
    __HAL_RCC_ETH1RX_CLK_ENABLE();
}
void HAL_ETH_RxAllocateCallback(uint8_t **buf) {
    static unsigned i;
    *buf = buffers[i++ % ETH_RX_DESC_CNT];
}
void HAL_ETH_RxLinkCallback(void **first, void **last, uint8_t *buf, uint16_t len) {
    CHECK(len <= sizeof(packet));
    *first = *last = buf;
    received = len;
}
static err_t output(struct netif *n, struct pbuf *p) {
    CHECK(p->tot_len <= sizeof(packet));
    CHECK(pbuf_copy_partial(p, packet, p->tot_len, 0) == p->tot_len);
    ETH_BufferTypeDef buf = {.buffer = packet, .len = p->tot_len};
    ETH_TxPacketConfigTypeDef cfg = {.Length = buf.len, .TxBuffer = &buf,
        .Attributes = ETH_TX_PACKETS_FEATURES_CRCPAD, .CRCPadCtrl = ETH_CRC_PAD_INSERT};
    CHECK(HAL_ETH_Transmit(&eth, &cfg, 100) == HAL_OK);
    return ERR_OK;
}
static err_t configure(struct netif *n) {
    n->name[0] = 'e'; n->name[1] = '0';
    n->mtu = 1500;
    n->hwaddr_len = 6;
    memcpy(n->hwaddr, mac, 6);
    n->output = etharp_output;
    n->linkoutput = output;
    n->flags = NETIF_FLAG_BROADCAST | NETIF_FLAG_ETHARP | NETIF_FLAG_ETHERNET;
    return ERR_OK;
}
static void poll_rx(void) {
    ++now;
    sys_check_timeouts();
    void *data = NULL;
    if (HAL_ETH_ReadData(&eth, &data) != HAL_OK) return;
    struct pbuf *p = pbuf_alloc(PBUF_RAW, received, PBUF_RAM);
    CHECK(p && pbuf_take(p, data, received) == ERR_OK);
    CHECK(nic.input(p, &nic) == ERR_OK);
}
static int link_up(void) {
    uint32_t status;
    CHECK(HAL_ETH_ReadPHYRegister(&eth, 0, 1, &status) == HAL_OK);
    return (status & 4) != 0;
}
static void send_udp(struct udp_pcb *u, const ip_addr_t *to, uint16_t port,
                     const void *bytes, uint16_t size) {
    struct pbuf *p = pbuf_alloc(PBUF_TRANSPORT, size, PBUF_RAM);
    CHECK(p && pbuf_take(p, bytes, size) == ERR_OK);
    CHECK(udp_sendto(u, p, to, port) == ERR_OK);
    pbuf_free(p);
}
#ifndef CLIENT
// One fixed lease for the peer. The lwIP client must send Discover then Request.
static void lease(void *arg, struct udp_pcb *u, struct pbuf *p, const ip_addr_t *from, uint16_t port) {
    uint8_t reply[300] = {0};
    CHECK(port == 68 && pbuf_copy_partial(p, reply, 243, 0) == 243);
    CHECK(reply[0] == 1 && reply[240] == 53 && (reply[242] == 1 || reply[242] == 3));
    reply[0] = 2;
    const uint8_t address[] = {192,168,7,2};
    memcpy(reply + 16, address, 4);
    const uint8_t opts[] = {53,1,reply[242] == 1 ? 2 : 5, 54,4,192,168,7,1,
                            1,4,255,255,255,0, 51,4,0,0,14,16, 255};
    memcpy(reply + 240, opts, sizeof(opts));
    pbuf_free(p);
    send_udp(u, IP_ADDR_BROADCAST, 68, reply, sizeof(reply));
}
#else
static unsigned pong;
static u8_t ping_reply(void *arg, struct raw_pcb *pcb, struct pbuf *p, const ip_addr_t *from) {
    if (ip_addr_cmp(from, &server) && p->tot_len == 28 && pbuf_get_at(p,20) == 0 &&
        pbuf_get_at(p,24) == 0x42 && pbuf_get_at(p,27) == 1) pong = 1;
    return 0;
}
static void ping(void) {
    struct raw_pcb *pcb = raw_new(1);
    CHECK(pcb);
    raw_recv(pcb, ping_reply, NULL);
    uint8_t request[8] = {8,0,0,0,0x42,1,0,1};
    uint16_t checksum = inet_chksum(request, sizeof(request));
    memcpy(request+2, &checksum, 2);
    struct pbuf *p = pbuf_alloc(PBUF_IP, sizeof(request), PBUF_RAM);
    CHECK(p && pbuf_take(p, request, sizeof(request)) == ERR_OK);
    CHECK(raw_sendto(pcb, p, &server) == ERR_OK);
    pbuf_free(p);
    while (!pong) poll_rx();
    raw_remove(pcb);
}
#endif
static void echo(void *arg, struct udp_pcb *u, struct pbuf *p, const ip_addr_t *from, uint16_t port) {
    uint8_t data[4];
    CHECK(p->tot_len == 4 && pbuf_copy_partial(p, data, 4, 0) == 4);
    CHECK(data[0] == 0xca && data[1] == 0xfe && data[2] == 0 && data[3] == echoes);
    pbuf_free(p);
#ifndef CLIENT
    send_udp(u, from, port, data, 4);
#endif
    ++echoes;
}

// Fixed, single-segment test transactions on an isolated two-node link.

static unsigned modbus_done, mqtt_done;
#ifdef CLIENT
static uint8_t sample[2];
#endif
static const uint8_t read_reg[] = {0,1,0,0,0,6,1,3,0,7,0,1};
static const uint8_t reg_value[] = {0,1,0,0,0,5,1,3,2,0x12,0x34};
static void write_tcp(struct tcp_pcb *pcb, const uint8_t *bytes, uint16_t len) {
    CHECK(tcp_write(pcb, bytes, len, TCP_WRITE_FLAG_COPY) == ERR_OK);
    CHECK(tcp_output(pcb) == ERR_OK);
}
static err_t tcp_input_cb(void *arg, struct tcp_pcb *pcb, struct pbuf *p, err_t err) {
    if (!p) return tcp_close(pcb);
    uint8_t msg[64];
    unsigned n = p->tot_len;
    CHECK(err == ERR_OK && n <= sizeof(msg) && pbuf_copy_partial(p,msg,n,0) == n);
    tcp_recved(pcb,n);
    pbuf_free(p);
#ifdef CLIENT
    CHECK(n == sizeof(reg_value) && !memcmp(msg,reg_value,n));
    memcpy(sample, msg + 9, sizeof(sample));
    modbus_done = 1;
#else
    if (pcb->local_port == 502) {
        CHECK(n == sizeof(read_reg) && !memcmp(msg,read_reg,n));
        write_tcp(pcb,reg_value,sizeof(reg_value));
        modbus_done = 1;
    } else if (n >= 12 && msg[0] == 0x10) {
        CHECK(msg[1] == n-2 && !memcmp(msg+4,"MQTT",4) && msg[8] == 4);
        const uint8_t connack[] = {0x20,2,0,0};
        write_tcp(pcb,connack,sizeof(connack));
    } else {
        CHECK(n == 12 && msg[0] == 0x32 && msg[1] == 10 && msg[2] == 0 && msg[3] == 4);
        CHECK(!memcmp(msg+4,"test",4) && msg[10] == 0x12 && msg[11] == 0x34);
        const uint8_t puback[] = {0x40,2,msg[8],msg[9]};
        write_tcp(pcb,puback,sizeof(puback));
        mqtt_done = 1;
    }
#endif
    return ERR_OK;
}

#ifdef CLIENT
static err_t connected(void *arg, struct tcp_pcb *pcb, err_t err) {
    CHECK(err == ERR_OK);
    tcp_recv(pcb,tcp_input_cb);
    write_tcp(pcb,read_reg,sizeof(read_reg));
    return ERR_OK;
}
static void published(void *arg, err_t result) {
    CHECK(result == ERR_OK);
    mqtt_done = 1;
}
static void broker_ready(mqtt_client_t *client, void *arg, mqtt_connection_status_t status) {
    CHECK(status == MQTT_CONNECT_ACCEPTED);
    CHECK(mqtt_publish(client,"test",sample,sizeof(sample),1,0,published,NULL) == ERR_OK);
}
#else
static err_t accepted(void *arg, struct tcp_pcb *pcb, err_t err) {
    CHECK(pcb && err == ERR_OK);
    tcp_recv(pcb,tcp_input_cb);
    return ERR_OK;
}
static void listen_port(uint16_t port) {
    struct tcp_pcb *p = tcp_new();
    CHECK(p && tcp_bind(p,IP_ADDR_ANY,port) == ERR_OK);
    p = tcp_listen(p);
    CHECK(p);
    tcp_accept(p,accepted);
}
#endif

int main(void) {
    STATUS = 1;
#ifdef CLIENT
    mac[5] = 2;
#endif
    eth.Instance = ETH;
    eth.Init = (ETH_InitTypeDef){.MACAddr = mac, .MediaInterface = HAL_ETH_RMII_MODE,
        .TxDesc = tx, .RxDesc = rx, .RxBuffLen = 1536};
    CHECK(HAL_ETH_Init(&eth) == HAL_OK);
    CHECK(HAL_ETH_WritePHYRegister(&eth, 0, 0, 0x8000) == HAL_OK && link_up());
    CHECK(HAL_ETH_Start(&eth) == HAL_OK);
    STATUS = 2;
    lwip_init();
    IP4_ADDR(&server,192,168,7,1);
    ip_addr_t ip = server, mask;
    IP4_ADDR(&mask,255,255,255,0);
#ifdef CLIENT
    ip_addr_set_zero(&ip);
#endif
    CHECK(netif_add(&nic, &ip, &mask, IP_ADDR_ANY, NULL, configure, ethernet_input));
    netif_set_default(&nic);
    netif_set_up(&nic);
    netif_set_link_up(&nic);
    STATUS = 3;
    struct udp_pcb *u = udp_new();
    CHECK(u && udp_bind(u, IP_ADDR_ANY, 9000) == ERR_OK);
    udp_recv(u, echo, NULL);
#ifdef CLIENT
    CHECK(dhcp_start(&nic) == ERR_OK);
    while (!dhcp_supplied_address(&nic)) poll_rx();
    CHECK(ip4_addr4(netif_ip4_addr(&nic)) == 2);
    STATUS = 4;
    ping();
#else
    listen_port(502);
    listen_port(1883);
    struct udp_pcb *dh = udp_new();
    CHECK(dh && udp_bind(dh, IP_ADDR_ANY, 67) == ERR_OK);
    udp_recv(dh, lease, NULL);
#endif
    STATUS = 5;
    for (unsigned i = 0; i < 6; ++i) {
        if (i == 3) {
            STATUS = 0x10;
            while (link_up()) {}
            STATUS = 0x20;
            while (!link_up()) {}
        }
#ifdef CLIENT
        uint8_t data[] = {0xca,0xfe,0,i};
        send_udp(u, &server, 9000, data, 4);
#endif
        while (echoes <= i) poll_rx();
    }
    STATUS = 0x30;
#ifdef CLIENT
    struct tcp_pcb *mb = tcp_new();
    CHECK(mb && tcp_connect(mb,&server,502,connected) == ERR_OK);
#endif
    while (!modbus_done) poll_rx();
    STATUS = 0x40;
#ifdef CLIENT
    mqtt_client_t *mqtt = mqtt_client_new();
    const struct mqtt_connect_client_info_t info = {.client_id = "h753"};
    CHECK(mqtt && mqtt_client_connect(mqtt,&server,1883,broker_ready,NULL,&info) == ERR_OK);
#endif
    while (!mqtt_done) poll_rx();
    STATUS = 0x600d;
    return 0;
}
