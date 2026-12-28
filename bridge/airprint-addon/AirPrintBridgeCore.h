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

bool ConvertBgraToRgb24(const uint8_t* src, size_t srcBytesPerRow,
	uint32_t width, uint32_t height, std::vector<uint8_t>& outRgb24);

bool ConvertBgraToGray8(const uint8_t* src, size_t srcBytesPerRow,
	uint32_t width, uint32_t height, std::vector<uint8_t>& outGray8);

std::string EscapeJsonString(const std::string& input);

std::string BuildSubmitJobRequestJson(const TargetSpec& target,
	const JobTicketSpec& ticket, uint32_t pageCount);

std::string BuildPageHeaderJson(uint32_t widthPx, uint32_t heightPx,
	uint32_t dpi, bool color, const std::string& duplex);

bool WriteIpcFrame(int fd, const std::string& payload);
bool ReadIpcFrame(int fd, std::string& outPayload, size_t maxBytes = kMaxIpcFrameBytes);
bool WriteAll(int fd, const uint8_t* data, size_t len);

} // namespace renku_airprint

#endif // RENKU_AIRPRINT_BRIDGE_CORE_H
