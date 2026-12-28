// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#ifndef RENKU_AIRPRINT_BRIDGE_CORE_H
#define RENKU_AIRPRINT_BRIDGE_CORE_H

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace renku_airprint {

static constexpr size_t kMaxIpcFrameBytes = 256 * 1024;
static constexpr uint32_t kMaxRasterWidthPx = 12000;
static constexpr uint32_t kMaxRasterHeightPx = 18000;
static constexpr size_t kMaxRasterPageBytes = 128u * 1024u * 1024u;

struct TargetSpec {
	std::string ip;
	uint16_t port;
	std::string hostHeader;
	std::string resourcePath;
	bool useTls;
	std::string instanceName;
	std::string uuid;
};

struct JobTicketSpec {
	std::string jobName;
	std::string userName;
	int32_t copies;
	bool color;
	std::string duplex; // "one_sided", "two_sided_long_edge", "two_sided_short_edge"
	std::string mediaName;
	uint32_t dpi;
};

float HundredthsMmToPoints(int32_t hundredthsMm);

bool ValidateRasterDimensions(uint32_t width, uint32_t height, bool color);

bool ConvertBgraToRgb24(const uint8_t* src, size_t srcBytesPerRow, size_t srcTotalBytes,
	uint32_t width, uint32_t height, std::vector<uint8_t>& outRgb24);

bool ConvertBgraToGray8(const uint8_t* src, size_t srcBytesPerRow, size_t srcTotalBytes,
	uint32_t width, uint32_t height, std::vector<uint8_t>& outGray8);

std::string EscapeJsonString(const std::string& input);

std::string BuildSubmitJobRequestJson(const TargetSpec& target,
	const JobTicketSpec& ticket, uint32_t pageCount);

std::string BuildPageHeaderJson(uint32_t widthPx, uint32_t heightPx,
	uint32_t dpi, bool color, const std::string& duplex);

bool WriteIpcFrame(int fd, const std::string& payload);
bool ReadIpcFrame(int fd, std::string& outPayload, size_t maxBytes = kMaxIpcFrameBytes);
bool WriteAll(int fd, const uint8_t* data, size_t len);

int32_t ParseClampedInt32(const char* text, int32_t minVal, int32_t maxVal, int32_t fallback);
std::string SanitizeLogMessage(const std::string& raw, size_t maxBytes = 512);
bool AppendSafeLogLine(const std::string& logPath, const char* level, const char* component,
	const std::string& message, size_t maxLogBytes = 2u * 1024u * 1024u);

} // namespace renku_airprint

#endif // RENKU_AIRPRINT_BRIDGE_CORE_H
