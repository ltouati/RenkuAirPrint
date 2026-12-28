// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

// Thin RenkuOS/Haiku Print Driver Add-on ("add-ons/Print/AirPrint").
// Bridges PrintAddOnServer (BPrintJob / BPicture spool files) to renku-airprintd
// over a local Unix domain socket without needing legacy transport add-ons.

#include "AirPrintBridgeCore.h"

#include <Alert.h>
#include <Bitmap.h>
#include <Directory.h>
#include <File.h>
#include <Message.h>
#include <Node.h>
#include <Picture.h>
#include <PrintJob.h>
#include <Rect.h>
#include <String.h>
#include <View.h>

#include <cstdlib>
#include <cstring>
#include <pwd.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <vector>

using namespace renku_airprint;

static const char* kAttrAirPrintIp = "be:airprint_ip";
static const char* kAttrAirPrintPort = "be:airprint_port";
static const char* kAttrAirPrintHost = "be:airprint_host";
static const char* kAttrAirPrintPath = "be:airprint_path";
static const char* kAttrAirPrintTls = "be:airprint_tls";
static const char* kAttrAirPrintInstance = "be:airprint_instance";
static const char* kAttrAirPrintUuid = "be:airprint_uuid";
static const char* kAttrAirPrintColor = "be:airprint_color";
static const char* kAttrAirPrintDuplex = "be:airprint_duplex";
static const char* kAttrAirPrintDpi = "be:airprint_dpi";
static const char* kAttrAirPrintMedia = "be:airprint_media";

static int
ConnectAirPrintDaemon()
{
	const char* sockPath = std::getenv("RENKU_AIRPRINTD_SOCKET");
	if (sockPath == nullptr || sockPath[0] == '\0')
		sockPath = "/tmp/renku-airprintd.sock";

	int fd = socket(AF_UNIX, SOCK_STREAM, 0);
	if (fd < 0)
		return -1;

	struct sockaddr_un addr;
	std::memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	if (std::strlen(sockPath) >= sizeof(addr.sun_path)) {
		close(fd);
		return -1;
	}
	std::strcpy(addr.sun_path, sockPath);

	if (connect(fd, reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr)) != 0) {
		close(fd);
		return -1;
	}
	return fd;
}

static bool
ReadTargetFromPrinterNode(BNode* spoolDir, TargetSpec& out, bool& outColor,
	std::string& outDuplex, uint32_t& outDpi, std::string& outMedia)
{
	if (spoolDir == nullptr)
		return false;

	BString ip, host, path, instance, uuid, duplex, media;
	int32 port = 631;
	int32 dpi = 300;
	bool tls = false;
	bool color = true;

	if (spoolDir->ReadAttrString(kAttrAirPrintIp, &ip) != B_OK || ip.IsEmpty())
		return false;
	spoolDir->ReadAttr(kAttrAirPrintPort, B_INT32_TYPE, 0, &port, sizeof(port));
	spoolDir->ReadAttrString(kAttrAirPrintHost, &host);
	if (host.IsEmpty())
		host = ip;
	if (spoolDir->ReadAttrString(kAttrAirPrintPath, &path) != B_OK || path.IsEmpty())
		path = "/ipp/print";
	spoolDir->ReadAttr(kAttrAirPrintTls, B_BOOL_TYPE, 0, &tls, sizeof(tls));
	spoolDir->ReadAttrString(kAttrAirPrintInstance, &instance);
	spoolDir->ReadAttrString(kAttrAirPrintUuid, &uuid);
	spoolDir->ReadAttr(kAttrAirPrintColor, B_BOOL_TYPE, 0, &color, sizeof(color));
	spoolDir->ReadAttrString(kAttrAirPrintDuplex, &duplex);
	spoolDir->ReadAttr(kAttrAirPrintDpi, B_INT32_TYPE, 0, &dpi, sizeof(dpi));
	spoolDir->ReadAttrString(kAttrAirPrintMedia, &media);

	out.ip = ip.String();
	out.port = static_cast<uint16_t>(port > 0 && port <= 65535 ? port : 631);
	out.hostHeader = host.String();
	out.resourcePath = path.String();
	out.useTls = tls;
	out.instanceName = instance.String();
	out.uuid = uuid.String();

	outColor = color;
	outDuplex = duplex.IsEmpty() ? "one_sided" : duplex.String();
	outDpi = static_cast<uint32_t>(dpi >= 72 && dpi <= 2400 ? dpi : 300);
	outMedia = media.IsEmpty() ? "iso_a4_210x297mm" : media.String();
	return true;
}

static std::string
CurrentUserName()
{
	struct passwd* pw = getpwuid(geteuid());
	if (pw != nullptr && pw->pw_name != nullptr && pw->pw_name[0] != '\0')
		return pw->pw_name;
	return "user";
}

extern "C" _EXPORT char*
add_printer(char* printerName)
{
	return printerName;
}

extern "C" _EXPORT BMessage*
default_settings(BNode* spoolDir)
{
	// Standard A4 default (595 x 842 pt) with 12 pt printable margins at 300 DPI
	int32 dpi = 300;
	if (spoolDir != nullptr)
		spoolDir->ReadAttr(kAttrAirPrintDpi, B_INT32_TYPE, 0, &dpi, sizeof(dpi));
	if (dpi < 72 || dpi > 2400)
		dpi = 300;

	BMessage* settings = new BMessage('okok');
	settings->AddInt64("xres", dpi);
	settings->AddInt64("yres", dpi);
	settings->AddRect("paper_rect", BRect(0, 0, 595, 842));
	settings->AddRect("printable_rect", BRect(12, 12, 583, 830));
	settings->AddInt32("orientation", 0);
	settings->AddInt32("copies", 1);
	settings->AddFloat("scale", 100.0f);
	return settings;
}

extern "C" _EXPORT BMessage*
config_page(BNode* spoolDir, BMessage* msg)
{
	if (msg == nullptr)
		return default_settings(spoolDir);
	BMessage* copy = new BMessage(*msg);
	copy->what = 'okok';
	if (!copy->HasRect("paper_rect"))
		copy->AddRect("paper_rect", BRect(0, 0, 595, 842));
	if (!copy->HasRect("printable_rect"))
		copy->AddRect("printable_rect", BRect(12, 12, 583, 830));
	return copy;
}

extern "C" _EXPORT BMessage*
config_job(BNode* spoolDir, BMessage* msg)
{
	return config_page(spoolDir, msg);
}

struct SpoolPageInfo {
	off_t firstPictureOffset;
	int32 pictureCount;
};

static bool
IndexSpoolFile(BFile* spoolFile, BMessage& outSettings, std::vector<SpoolPageInfo>& outPages)
{
	print_file_header header;
	if (spoolFile->Seek(0, SEEK_SET) != 0)
		return false;
	if (spoolFile->Read(&header, sizeof(header)) != sizeof(header))
		return false;
	if (header.page_count <= 0 || header.page_count > 1000)
		return false;
	if (outSettings.Unflatten(spoolFile) != B_OK)
		return false;

	off_t fileSize = 0;
	if (spoolFile->GetSize(&fileSize) != B_OK)
		return false;

	outPages.clear();
	outPages.reserve(static_cast<size_t>(header.page_count));
	for (int32 i = 0; i < header.page_count; ++i) {
		off_t pageStart = spoolFile->Position();
		int32 pictureCount = 0;
		off_t nextPage = 0;
		if (spoolFile->Read(&pictureCount, sizeof(pictureCount)) != sizeof(pictureCount)
			|| spoolFile->Read(&nextPage, sizeof(nextPage)) != sizeof(nextPage)
			|| pictureCount < 0 || nextPage <= pageStart || nextPage > fileSize) {
			return false;
		}
		// Skip _page_header_ reserved padding (10 * int32)
		off_t firstPic = pageStart + static_cast<off_t>(sizeof(int32) + sizeof(off_t) + sizeof(int32) * 10);
		if (firstPic > fileSize)
			return false;
		outPages.push_back(SpoolPageInfo{firstPic, pictureCount});
		if (spoolFile->Seek(nextPage, SEEK_SET) != nextPage)
			return false;
	}
	return !outPages.empty();
}

extern "C" _EXPORT BMessage*
take_job(BFile* spoolFile, BNode* spoolDir, BMessage*)
{
	BMessage* result = new BMessage('baad');
	if (spoolFile == nullptr || spoolDir == nullptr)
		return result;

	TargetSpec target;
	bool color = true;
	std::string duplex;
	uint32_t defaultDpi = 300;
	std::string mediaName;
	if (!ReadTargetFromPrinterNode(spoolDir, target, color, duplex, defaultDpi, mediaName)) {
		BAlert* alert = new BAlert("AirPrint",
			"This AirPrint printer is missing its network address. Re-add it in RenkuAirPrint.",
			"OK");
		alert->Go();
		return result;
	}

	BMessage jobSettings;
	std::vector<SpoolPageInfo> pages;
	if (!IndexSpoolFile(spoolFile, jobSettings, pages))
		return result;

	int32 xdpi = static_cast<int32>(defaultDpi);
	if (jobSettings.FindInt32("xres", &xdpi) != B_OK) {
		int64 x64 = 0;
		if (jobSettings.FindInt64("xres", &x64) == B_OK)
			xdpi = static_cast<int32>(x64);
	}
	uint32_t dpi = static_cast<uint32_t>(xdpi >= 72 && xdpi <= 2400 ? xdpi : defaultDpi);

	BRect paperRect(0, 0, 595, 842);
	jobSettings.FindRect("paper_rect", &paperRect);
	if (!paperRect.IsValid() || paperRect.Width() <= 0 || paperRect.Height() <= 0)
		paperRect.Set(0, 0, 595, 842);

	int32 totalPages = static_cast<int32>(pages.size());
	int32 firstPage = 1;
	int32 lastPage = totalPages;
	jobSettings.FindInt32("first_page", &firstPage);
	jobSettings.FindInt32("last_page", &lastPage);
	if (firstPage < 1)
		firstPage = 1;
	if (lastPage < firstPage || lastPage > totalPages)
		lastPage = totalPages;
	uint32_t pageCount = static_cast<uint32_t>(lastPage - firstPage + 1);

	int32 copies = 1;
	jobSettings.FindInt32("copies", &copies);

	BString jobDesc("RenkuOS Document");
	spoolFile->ReadAttrString("_spool/Description", &jobDesc);

	JobTicketSpec ticket;
	ticket.jobName = jobDesc.String();
	ticket.userName = CurrentUserName();
	ticket.copies = copies;
	ticket.color = color;
	ticket.duplex = duplex;
	ticket.mediaName = mediaName;
	ticket.dpi = dpi;

	int fd = ConnectAirPrintDaemon();
	if (fd < 0) {
		BAlert* alert = new BAlert("AirPrint",
			"Could not connect to renku-airprintd. Make sure the AirPrint service is running.",
			"OK");
		alert->Go();
		return result;
	}

	std::string submitJson = BuildSubmitJobRequestJson(target, ticket, pageCount);
	std::string reply;
	if (!WriteIpcFrame(fd, submitJson) || !ReadIpcFrame(fd, reply)
		|| reply.find("\"ready_for_pages\"") == std::string::npos) {
		close(fd);
		return result;
	}

	uint32_t widthPx = static_cast<uint32_t>((paperRect.Width() * dpi + 71.0f) / 72.0f);
	uint32_t heightPx = static_cast<uint32_t>((paperRect.Height() * dpi + 71.0f) / 72.0f);
	if (widthPx == 0)
		widthPx = 2480;
	if (heightPx == 0)
		heightPx = 3508;

	BRect bmpRect(0, 0, static_cast<float>(widthPx - 1), static_cast<float>(heightPx - 1));
	BBitmap bitmap(bmpRect, B_RGB32, true);
	if (bitmap.InitCheck() != B_OK) {
		close(fd);
		return result;
	}
	BView* view = new BView(bmpRect, "airprint_render", B_FOLLOW_ALL, B_WILL_DRAW);
	bitmap.AddChild(view);

	std::vector<uint8_t> rasterBuf;
	bool ok = true;
	const float scale = static_cast<float>(dpi) / 72.0f;

	for (int32 p = firstPage - 1; p < lastPage && ok; ++p) {
		const SpoolPageInfo& page = pages[static_cast<size_t>(p)];
		if (spoolFile->Seek(page.firstPictureOffset, SEEK_SET) != page.firstPictureOffset) {
			ok = false;
			break;
		}
		if (bitmap.Lock()) {
			view->SetHighColor(255, 255, 255, 255);
			view->FillRect(bmpRect);
			view->SetScale(scale);

			for (int32 picIdx = 0; picIdx < page.pictureCount; ++picIdx) {
				BPoint where;
				BRect clip;
				BPicture pic;
				if (spoolFile->Read(&where, sizeof(where)) != sizeof(where)
					|| spoolFile->Read(&clip, sizeof(clip)) != sizeof(clip)
					|| pic.Unflatten(spoolFile) != B_OK) {
					ok = false;
					break;
				}
				view->DrawPicture(&pic, where);
			}

			view->Sync();
			bitmap.Unlock();
		} else {
			ok = false;
			break;
		}
		if (!ok)
			break;

		bool converted = color
			? ConvertBgraToRgb24(static_cast<const uint8_t*>(bitmap.Bits()),
				static_cast<size_t>(bitmap.BytesPerRow()), widthPx, heightPx, rasterBuf)
			: ConvertBgraToGray8(static_cast<const uint8_t*>(bitmap.Bits()),
				static_cast<size_t>(bitmap.BytesPerRow()), widthPx, heightPx, rasterBuf);
		if (!converted) {
			ok = false;
			break;
		}

		std::string pageHdr = BuildPageHeaderJson(widthPx, heightPx, dpi, color, duplex);
		if (!WriteIpcFrame(fd, pageHdr)
			|| !WriteAll(fd, rasterBuf.data(), rasterBuf.size())) {
			ok = false;
			break;
		}
	}

	if (ok && ReadIpcFrame(fd, reply)
		&& reply.find("\"job_submitted\"") != std::string::npos) {
		result->what = 'okok';
	}

	close(fd);
	return result;
}
