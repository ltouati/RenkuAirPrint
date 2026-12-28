// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#include "AirPrintBridgeCore.h"

#include <cassert>
#include <cmath>
#include <cstdio>
#include <sys/socket.h>
#include <unistd.h>

using namespace renku_airprint;

static void TestUnits()
{
	// A4: 210.00 mm = 595.28 pt
	float a4w = HundredthsMmToPoints(21000);
	assert(std::fabs(a4w - 595.2756f) < 0.05f);
	// Letter: 215.90 mm = 612.00 pt
	float letterW = HundredthsMmToPoints(21590);
	assert(std::fabs(letterW - 612.0f) < 0.05f);
}

static void TestBgraConversionsAndBoundsChecking()
{
	// 2x2 BGRA image with padded stride of 12 bytes/row (instead of 8)
	uint8_t bgra[24] = {};
	// Row 0, px 0: R=0x11, G=0x22, B=0x33, A=0xFF -> BGRA = 33,22,11,FF
	bgra[0] = 0x33; bgra[1] = 0x22; bgra[2] = 0x11; bgra[3] = 0xFF;
	// Row 0, px 1: Pure white
	bgra[4] = 0xFF; bgra[5] = 0xFF; bgra[6] = 0xFF; bgra[7] = 0xFF;
	// Row 1 (offset 12), px 0: Pure black
	bgra[12] = 0x00; bgra[13] = 0x00; bgra[14] = 0x00; bgra[15] = 0xFF;
	// Row 1 (offset 12), px 1: R=200, G=100, B=50
	bgra[16] = 50; bgra[17] = 100; bgra[18] = 200; bgra[19] = 0xFF;

	std::vector<uint8_t> rgb;
	assert(ConvertBgraToRgb24(bgra, 12, sizeof(bgra), 2, 2, rgb));
	assert(rgb.size() == 12);
	assert(rgb[0] == 0x11 && rgb[1] == 0x22 && rgb[2] == 0x33);
	assert(rgb[3] == 0xFF && rgb[4] == 0xFF && rgb[5] == 0xFF);
	assert(rgb[6] == 0x00 && rgb[7] == 0x00 && rgb[8] == 0x00);
	assert(rgb[9] == 200 && rgb[10] == 100 && rgb[11] == 50);

	std::vector<uint8_t> gray;
	assert(ConvertBgraToGray8(bgra, 12, sizeof(bgra), 2, 2, gray));
	assert(gray.size() == 4);
	assert(gray[1] == 255); // pure white preserved
	assert(gray[2] == 0);   // pure black preserved
	assert(gray[3] > 100 && gray[3] < 140);

	// Reject truncated srcTotalBytes (prevents OOB read on mismatched stride/height)
	assert(!ConvertBgraToRgb24(bgra, 12, 16, 2, 2, rgb));
	assert(!ConvertBgraToGray8(bgra, 12, 16, 2, 2, gray));

	// Reject stride smaller than width * 4
	assert(!ConvertBgraToRgb24(bgra, 4, sizeof(bgra), 2, 2, rgb));

	// Reject oversized dimensions exceeding byte budget
	assert(!ValidateRasterDimensions(12000, 18000, true));
	assert(ValidateRasterDimensions(2480, 3508, true));
}

static void TestJsonEscapingAndPayloads()
{
	std::string esc = EscapeJsonString("Doc \"A\" \\ \n\t");
	assert(esc == "Doc \\\"A\\\" \\\\ \\n\\t");

	TargetSpec t{"192.168.1.50", 631, "printer.local", "/ipp/print", true, "Office._ipps._tcp.local", "uuid-1"};
	JobTicketSpec j{"Report \"Q4\"", "ltouati", 2, true, "two_sided_long_edge", "iso_a4_210x297mm", 300};
	std::string json = BuildSubmitJobRequestJson(t, j, 3);
	assert(json.find("\"cmd\":\"submit_raster_job\"") != std::string::npos);
	assert(json.find("\"page_count\":3") != std::string::npos);
	assert(json.find("\"use_tls\":true") != std::string::npos);
	assert(json.find("Report \\\"Q4\\\"") != std::string::npos);

	std::string hdr = BuildPageHeaderJson(2480, 3508, 300, false, "one_sided");
	assert(hdr.find("\"width_px\":2480") != std::string::npos);
	assert(hdr.find("\"color_mode\":\"monochrome\"") != std::string::npos);
}

static void TestIpcFramingOverSocketpair()
{
	int fds[2] = {-1, -1};
	assert(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
	std::string msg = "{\"cmd\":\"ping\"}";
	assert(WriteIpcFrame(fds[0], msg));
	std::string got;
	assert(ReadIpcFrame(fds[1], got));
	assert(got == msg);

	// Reject oversized length frame
	uint8_t badLen[4] = {0x10, 0x00, 0x00, 0x00};
	assert(WriteAll(fds[0], badLen, 4));
	assert(!ReadIpcFrame(fds[1], got, 1024));

	close(fds[0]);
	close(fds[1]);
}

int main()
{
	TestUnits();
	TestBgraConversionsAndBoundsChecking();
	TestJsonEscapingAndPayloads();
	TestIpcFramingOverSocketpair();
	std::puts("[OK] All AirPrintBridgeCore C++ tests passed");
	return 0;
}
