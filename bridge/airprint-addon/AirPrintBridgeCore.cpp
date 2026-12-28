// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#include "AirPrintBridgeCore.h"

#include <arpa/inet.h>
#include <cerrno>
#include <cstdio>
#include <limits>
#include <sstream>
#include <sys/socket.h>
#include <unistd.h>

#ifndef MSG_NOSIGNAL
#define MSG_NOSIGNAL 0
#endif

namespace renku_airprint {

float
HundredthsMmToPoints(int32_t hundredthsMm)
{
	return static_cast<float>(hundredthsMm) * 72.0f / 2540.0f;
}

bool
ValidateRasterDimensions(uint32_t width, uint32_t height, bool color)
{
	if (width == 0 || height == 0 || width > kMaxRasterWidthPx || height > kMaxRasterHeightPx)
		return false;
	const size_t bpp = color ? 3u : 1u;
	const size_t pixels = static_cast<size_t>(width) * static_cast<size_t>(height);
	// Also ensure the 4-bpp BGRA intermediate BBitmap stays within reasonable bounds.
	if (pixels > kMaxRasterPageBytes / 4u)
		return false;
	return pixels <= kMaxRasterPageBytes / bpp;
}

static bool
CheckBgraSourceBounds(const uint8_t* src, size_t srcBytesPerRow, size_t srcTotalBytes,
	uint32_t width, uint32_t height)
{
	if (src == nullptr || width == 0 || height == 0)
		return false;
	if (width > kMaxRasterWidthPx || height > kMaxRasterHeightPx)
		return false;
	const size_t minRowBytes = static_cast<size_t>(width) * 4u;
	if (srcBytesPerRow < minRowBytes)
		return false;
	// Overflow-safe check that (height - 1) * srcBytesPerRow + minRowBytes <= srcTotalBytes
	if (height > 1 && srcBytesPerRow > srcTotalBytes / static_cast<size_t>(height - 1))
		return false;
	const size_t lastRowStart = static_cast<size_t>(height - 1) * srcBytesPerRow;
	if (lastRowStart > srcTotalBytes || srcTotalBytes - lastRowStart < minRowBytes)
		return false;
	return true;
}

bool
ConvertBgraToRgb24(const uint8_t* src, size_t srcBytesPerRow, size_t srcTotalBytes,
	uint32_t width, uint32_t height, std::vector<uint8_t>& outRgb24)
{
	if (!ValidateRasterDimensions(width, height, true)
		|| !CheckBgraSourceBounds(src, srcBytesPerRow, srcTotalBytes, width, height)) {
		return false;
	}

	const size_t totalBytes = static_cast<size_t>(width) * static_cast<size_t>(height) * 3u;
	outRgb24.resize(totalBytes);
	uint8_t* dst = outRgb24.data();

	for (uint32_t y = 0; y < height; ++y) {
		const uint8_t* row = src + static_cast<size_t>(y) * srcBytesPerRow;
		for (uint32_t x = 0; x < width; ++x) {
			const uint8_t b = row[x * 4 + 0];
			const uint8_t g = row[x * 4 + 1];
			const uint8_t r = row[x * 4 + 2];
			*dst++ = r;
			*dst++ = g;
			*dst++ = b;
		}
	}
	return true;
}

bool
ConvertBgraToGray8(const uint8_t* src, size_t srcBytesPerRow, size_t srcTotalBytes,
	uint32_t width, uint32_t height, std::vector<uint8_t>& outGray8)
{
	if (!ValidateRasterDimensions(width, height, false)
		|| !CheckBgraSourceBounds(src, srcBytesPerRow, srcTotalBytes, width, height)) {
		return false;
	}

	const size_t totalBytes = static_cast<size_t>(width) * static_cast<size_t>(height);
	outGray8.resize(totalBytes);
	uint8_t* dst = outGray8.data();

	for (uint32_t y = 0; y < height; ++y) {
		const uint8_t* row = src + static_cast<size_t>(y) * srcBytesPerRow;
		for (uint32_t x = 0; x < width; ++x) {
			const uint32_t b = row[x * 4 + 0];
			const uint32_t g = row[x * 4 + 1];
			const uint32_t r = row[x * 4 + 2];
			if (r == g && g == b) {
				*dst++ = static_cast<uint8_t>(r);
			} else {
				*dst++ = static_cast<uint8_t>((r * 77u + g * 150u + b * 29u) >> 8);
			}
		}
	}
	return true;
}

std::string
EscapeJsonString(const std::string& input)
{
	std::string out;
	out.reserve(input.size() + 8);
	for (unsigned char c : input) {
		switch (c) {
			case '"': out += "\\\""; break;
			case '\\': out += "\\\\"; break;
			case '\b': out += "\\b"; break;
			case '\f': out += "\\f"; break;
			case '\n': out += "\\n"; break;
			case '\r': out += "\\r"; break;
			case '\t': out += "\\t"; break;
			default:
				if (c < 0x20) {
					char hex[8];
					std::snprintf(hex, sizeof(hex), "\\u%04x", static_cast<unsigned>(c));
					out += hex;
				} else {
					out.push_back(static_cast<char>(c));
				}
				break;
		}
	}
	return out;
}

std::string
BuildSubmitJobRequestJson(const TargetSpec& target, const JobTicketSpec& ticket,
	uint32_t pageCount)
{
	std::ostringstream oss;
	oss << "{\"cmd\":\"submit_raster_job\","
		<< "\"target\":{"
		<< "\"ip\":\"" << EscapeJsonString(target.ip) << "\","
		<< "\"port\":" << target.port << ","
		<< "\"host_header\":\"" << EscapeJsonString(target.hostHeader) << "\","
		<< "\"resource_path\":\"" << EscapeJsonString(target.resourcePath) << "\","
		<< "\"use_tls\":" << (target.useTls ? "true" : "false") << ","
		<< "\"instance_name\":";
	if (target.instanceName.empty())
		oss << "null";
	else
		oss << "\"" << EscapeJsonString(target.instanceName) << "\"";
	oss << ",\"uuid\":";
	if (target.uuid.empty())
		oss << "null";
	else
		oss << "\"" << EscapeJsonString(target.uuid) << "\"";
	oss << "},\"ticket\":{"
		<< "\"job_name\":\"" << EscapeJsonString(ticket.jobName) << "\","
		<< "\"user_name\":\"" << EscapeJsonString(ticket.userName) << "\","
		<< "\"copies\":" << (ticket.copies < 1 ? 1 : ticket.copies) << ","
		<< "\"color_mode\":\"" << (ticket.color ? "color" : "monochrome") << "\","
		<< "\"duplex\":\"" << EscapeJsonString(ticket.duplex.empty() ? "one_sided" : ticket.duplex) << "\","
		<< "\"media_name\":";
	if (ticket.mediaName.empty())
		oss << "null";
	else
		oss << "\"" << EscapeJsonString(ticket.mediaName) << "\"";
	oss << ",\"dpi\":" << (ticket.dpi < 72 ? 300 : ticket.dpi)
		<< ",\"preferred_format\":null"
		<< "},\"page_count\":" << pageCount << "}";
	return oss.str();
}

std::string
BuildPageHeaderJson(uint32_t widthPx, uint32_t heightPx, uint32_t dpi,
	bool color, const std::string& duplex)
{
	std::ostringstream oss;
	oss << "{\"width_px\":" << widthPx
		<< ",\"height_px\":" << heightPx
		<< ",\"dpi\":" << (dpi < 72 ? 300 : dpi)
		<< ",\"color_mode\":\"" << (color ? "color" : "monochrome") << "\""
		<< ",\"duplex\":\"" << EscapeJsonString(duplex.empty() ? "one_sided" : duplex) << "\"}";
	return oss.str();
}

bool
WriteAll(int fd, const uint8_t* data, size_t len)
{
	size_t written = 0;
	while (written < len) {
		ssize_t n = send(fd, data + written, len - written, MSG_NOSIGNAL);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			if (errno == ENOTSOCK) {
				n = write(fd, data + written, len - written);
				if (n < 0) {
					if (errno == EINTR)
						continue;
					return false;
				}
			} else {
				return false;
			}
		}
		if (n == 0)
			return false;
		written += static_cast<size_t>(n);
	}
	return true;
}

static bool
ReadExact(int fd, uint8_t* data, size_t len)
{
	size_t got = 0;
	while (got < len) {
		ssize_t n = read(fd, data + got, len - got);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			return false;
		}
		if (n == 0)
			return false;
		got += static_cast<size_t>(n);
	}
	return true;
}

bool
WriteIpcFrame(int fd, const std::string& payload)
{
	if (payload.empty() || payload.size() > kMaxIpcFrameBytes)
		return false;
	uint32_t netLen = htonl(static_cast<uint32_t>(payload.size()));
	if (!WriteAll(fd, reinterpret_cast<const uint8_t*>(&netLen), sizeof(netLen)))
		return false;
	return WriteAll(fd, reinterpret_cast<const uint8_t*>(payload.data()), payload.size());
}

bool
ReadIpcFrame(int fd, std::string& outPayload, size_t maxBytes)
{
	uint32_t netLen = 0;
	if (!ReadExact(fd, reinterpret_cast<uint8_t*>(&netLen), sizeof(netLen)))
		return false;
	uint32_t len = ntohl(netLen);
	if (len == 0 || len > maxBytes || len > kMaxIpcFrameBytes)
		return false;
	outPayload.assign(len, '\0');
	return ReadExact(fd, reinterpret_cast<uint8_t*>(&outPayload[0]), len);
}

} // namespace renku_airprint
