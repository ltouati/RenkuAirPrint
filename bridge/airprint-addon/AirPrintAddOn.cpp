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
#include <Region.h>
#include <String.h>
#include <View.h>

#include <cmath>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <exception>
#include <fcntl.h>
#include <limits>
#include <pwd.h>
#include <string>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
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

static constexpr int32 kMaxPicturesPerPage = 65536;

static std::string
DefaultDaemonSocketPath()
{
	const char* envSock = std::getenv("RENKU_AIRPRINTD_SOCKET");
	if (envSock != nullptr && envSock[0] != '\0')
		return envSock;
	const char* xdg = std::getenv("XDG_RUNTIME_DIR");
	if (xdg != nullptr && xdg[0] != '\0')
		return std::string(xdg) + "/renku/renku-airprintd.sock";
	const char* home = std::getenv("HOME");
	if (home != nullptr && home[0] != '\0')
		return std::string(home) + "/config/var/run/renku/renku-airprintd.sock";
	return "/boot/home/config/var/run/renku/renku-airprintd.sock";
}

static std::string
DefaultLogPath()
{
	const char* envLog = std::getenv("RENKU_AIRPRINT_LOG");
	if (envLog != nullptr && envLog[0] != '\0')
		return envLog;
	const char* home = std::getenv("HOME");
	if (home != nullptr && home[0] != '\0')
		return std::string(home) + "/config/var/log/renku-airprint.log";
	return "/boot/home/config/var/log/renku-airprint.log";
}

static void
LogAddon(const char* level, const char* fmt, ...)
{
	char msg[512];
	va_list ap;
	va_start(ap, fmt);
	std::vsnprintf(msg, sizeof(msg), fmt, ap);
	va_end(ap);

	time_t now = std::time(nullptr);
	struct tm tmBuf;
	gmtime_r(&now, &tmBuf);
	char ts[32];
	std::strftime(ts, sizeof(ts), "%Y-%m-%d %H:%M:%S.000Z", &tmBuf);

	std::string logPath = DefaultLogPath();
	int fd = open(logPath.c_str(), O_WRONLY | O_CREAT | O_APPEND | O_NOFOLLOW, 0600);
	if (fd >= 0) {
		char line[640];
		int n = std::snprintf(line, sizeof(line), "[%s] [%s] [addon] %s\n", ts, level, msg);
		if (n > 0)
			(void)write(fd, line, static_cast<size_t>(n));
		close(fd);
	}
}

static void
TrySpawnDaemon(const char* binPath)
{
	if (access(binPath, X_OK) != 0)
		return;
	LogAddon("INFO", "auto-starting %s", binPath);
	pid_t pid = fork();
	if (pid == 0) {
		setsid();
		int devnull = open("/dev/null", O_RDWR);
		if (devnull >= 0) {
			dup2(devnull, STDIN_FILENO);
			dup2(devnull, STDOUT_FILENO);
			dup2(devnull, STDERR_FILENO);
			if (devnull > 2)
				close(devnull);
		}
		char* const argv[] = {const_cast<char*>(binPath), nullptr};
		execv(binPath, argv);
		_exit(127);
	}
}

static int
ConnectSocketOnce(const std::string& sockPath)
{
#ifdef SOCK_CLOEXEC
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
#else
	int fd = socket(AF_UNIX, SOCK_STREAM, 0);
#endif
	if (fd < 0)
		return -1;

	struct timeval tv;
	tv.tv_sec = 60;
	tv.tv_usec = 0;
	(void)setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
	(void)setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));

	struct sockaddr_un addr;
	std::memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	if (sockPath.size() >= sizeof(addr.sun_path)) {
		close(fd);
		return -1;
	}
	std::memcpy(addr.sun_path, sockPath.c_str(), sockPath.size() + 1);

	if (connect(fd, reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr)) != 0) {
		close(fd);
		return -1;
	}
	return fd;
}

static int
ConnectAirPrintDaemon()
{
	std::string sockPath = DefaultDaemonSocketPath();
	int fd = ConnectSocketOnce(sockPath);
	if (fd >= 0)
		return fd;

	TrySpawnDaemon("/boot/system/bin/renku-mdnsd");
	TrySpawnDaemon("/boot/system/bin/renku-airprintd");
	for (int attempt = 0; attempt < 40; ++attempt) {
		usleep(50 * 1000);
		fd = ConnectSocketOnce(sockPath);
		if (fd >= 0)
			return fd;
	}
	LogAddon("ERROR", "could not connect to renku-airprintd at %s", sockPath.c_str());
	return -1;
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

	int32 readPort = 631;
	if (spoolDir->ReadAttr(kAttrAirPrintPort, B_INT32_TYPE, 0, &readPort, sizeof(readPort))
			== static_cast<ssize_t>(sizeof(readPort))) {
		port = readPort;
	}

	spoolDir->ReadAttrString(kAttrAirPrintHost, &host);
	if (host.IsEmpty())
		host = ip;
	if (spoolDir->ReadAttrString(kAttrAirPrintPath, &path) != B_OK || path.IsEmpty())
		path = "/ipp/print";

	bool readTls = false;
	if (spoolDir->ReadAttr(kAttrAirPrintTls, B_BOOL_TYPE, 0, &readTls, sizeof(readTls))
			== static_cast<ssize_t>(sizeof(readTls))) {
		tls = readTls;
	}

	spoolDir->ReadAttrString(kAttrAirPrintInstance, &instance);
	spoolDir->ReadAttrString(kAttrAirPrintUuid, &uuid);

	bool readColor = true;
	if (spoolDir->ReadAttr(kAttrAirPrintColor, B_BOOL_TYPE, 0, &readColor, sizeof(readColor))
			== static_cast<ssize_t>(sizeof(readColor))) {
		color = readColor;
	}

	spoolDir->ReadAttrString(kAttrAirPrintDuplex, &duplex);

	int32 readDpi = 300;
	if (spoolDir->ReadAttr(kAttrAirPrintDpi, B_INT32_TYPE, 0, &readDpi, sizeof(readDpi))
			== static_cast<ssize_t>(sizeof(readDpi))) {
		dpi = readDpi;
	}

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
	if (spoolDir != nullptr) {
		int32 attrDpi = 300;
		if (spoolDir->ReadAttr(kAttrAirPrintDpi, B_INT32_TYPE, 0, &attrDpi, sizeof(attrDpi))
				== static_cast<ssize_t>(sizeof(attrDpi))) {
			dpi = attrDpi;
		}
	}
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
	BMessage* copy = config_page(spoolDir, msg);
	// Haiku BPrintJob::_HandlePrintSetup() requires first_page and last_page
	// to succeed; otherwise ConfigJob() returns B_ERROR.
	if (!copy->HasInt32("first_page"))
		copy->AddInt32("first_page", 1);
	if (!copy->HasInt32("last_page"))
		copy->AddInt32("last_page", std::numeric_limits<int32>::max());
	if (!copy->HasInt32("copies"))
		copy->AddInt32("copies", 1);
	return copy;
}

struct SpoolPageInfo {
	off_t firstPictureOffset;
	off_t nextPageOffset;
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
	if (spoolFile->GetSize(&fileSize) != B_OK || fileSize <= 0)
		return false;

	outPages.clear();
	outPages.reserve(static_cast<size_t>(header.page_count));
	for (int32 i = 0; i < header.page_count; ++i) {
		off_t pageStart = spoolFile->Position();
		int32 pictureCount = 0;
		off_t nextPage = 0;
		if (spoolFile->Read(&pictureCount, sizeof(pictureCount)) != sizeof(pictureCount)
			|| spoolFile->Read(&nextPage, sizeof(nextPage)) != sizeof(nextPage)
			|| pictureCount < 0 || pictureCount > kMaxPicturesPerPage) {
			return false;
		}
		// Skip _page_header_ reserved padding (10 * int32)
		off_t firstPic = pageStart
			+ static_cast<off_t>(sizeof(int32) + sizeof(off_t) + sizeof(int32) * 10);
		if (firstPic > fileSize)
			return false;

		const bool isLastPage = (i + 1 == header.page_count);
		// Haiku BPrintJob::_EndLastPage() writes next_page == 0 on the final page.
		if (nextPage == 0) {
			if (!isLastPage)
				return false;
		} else {
			if (nextPage < firstPic || nextPage > fileSize)
				return false;
		}

		outPages.push_back(SpoolPageInfo{firstPic, nextPage > 0 ? nextPage : fileSize, pictureCount});
		if (!isLastPage) {
			if (spoolFile->Seek(nextPage, SEEK_SET) != nextPage)
				return false;
		}
	}
	return !outPages.empty();
}

static BMessage*
TakeJobImpl(BFile* spoolFile, BNode* spoolDir)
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
		LogAddon("ERROR", "printer node missing be:airprint_ip attribute");
		BAlert* alert = new BAlert("AirPrint",
			"This AirPrint printer is missing its network address. Re-add it in RenkuAirPrint.",
			"OK");
		alert->Go();
		return result;
	}

	BMessage jobSettings;
	std::vector<SpoolPageInfo> pages;
	if (!IndexSpoolFile(spoolFile, jobSettings, pages)) {
		LogAddon("ERROR", "failed to index Haiku print spool file");
		return result;
	}
	LogAddon("INFO", "take_job start: target=%s:%u tls=%d pages=%zu",
		target.ip.c_str(), static_cast<unsigned>(target.port), target.useTls ? 1 : 0, pages.size());

	int32 xdpi = static_cast<int32>(defaultDpi);
	if (jobSettings.FindInt32("xres", &xdpi) != B_OK) {
		int64 x64 = 0;
		if (jobSettings.FindInt64("xres", &x64) == B_OK)
			xdpi = static_cast<int32>(x64);
	}
	uint32_t dpi = static_cast<uint32_t>(xdpi >= 72 && xdpi <= 2400 ? xdpi : defaultDpi);

	BRect paperRect(0, 0, 595, 842);
	jobSettings.FindRect("paper_rect", &paperRect);
	if (!paperRect.IsValid()
		|| !std::isfinite(paperRect.left) || !std::isfinite(paperRect.top)
		|| !std::isfinite(paperRect.right) || !std::isfinite(paperRect.bottom)
		|| paperRect.Width() <= 0.0f || paperRect.Height() <= 0.0f) {
		paperRect.Set(0, 0, 595, 842);
	}

	const double rawW = (static_cast<double>(paperRect.Width()) * dpi + 71.0) / 72.0;
	const double rawH = (static_cast<double>(paperRect.Height()) * dpi + 71.0) / 72.0;
	if (!std::isfinite(rawW) || !std::isfinite(rawH)
		|| rawW < 1.0 || rawH < 1.0
		|| rawW > static_cast<double>(kMaxRasterWidthPx)
		|| rawH > static_cast<double>(kMaxRasterHeightPx)) {
		return result;
	}
	const uint32_t widthPx = static_cast<uint32_t>(rawW);
	const uint32_t heightPx = static_cast<uint32_t>(rawH);
	if (!ValidateRasterDimensions(widthPx, heightPx, color))
		return result;

	int32 totalPages = static_cast<int32>(pages.size());
	int32 firstPage = 1;
	int32 lastPage = totalPages;
	jobSettings.FindInt32("first_page", &firstPage);
	jobSettings.FindInt32("last_page", &lastPage);
	if (firstPage < 1)
		firstPage = 1;
	if (firstPage > totalPages)
		firstPage = totalPages;
	if (lastPage < firstPage || lastPage > totalPages)
		lastPage = totalPages;
	uint32_t pageCount = static_cast<uint32_t>(lastPage - firstPage + 1);

	int32 copies = 1;
	jobSettings.FindInt32("copies", &copies);
	if (copies < 1)
		copies = 1;
	if (copies > 999)
		copies = 999;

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
		|| reply.find("\"status\":\"ready_for_pages\"") == std::string::npos) {
		close(fd);
		return result;
	}

	BRect bmpRect(0, 0, static_cast<float>(widthPx - 1), static_cast<float>(heightPx - 1));
	BBitmap bitmap(bmpRect, B_RGB32, true);
	if (bitmap.InitCheck() != B_OK || bitmap.BytesPerRow() <= 0 || bitmap.BitsLength() <= 0) {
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
			view->ConstrainClippingRegion(nullptr);
			view->SetHighColor(255, 255, 255, 255);
			view->FillRect(bmpRect);
			view->SetScale(scale);

			for (int32 picIdx = 0; picIdx < page.pictureCount; ++picIdx) {
				if (spoolFile->Position() >= page.nextPageOffset) {
					ok = false;
					break;
				}
				BPoint where;
				BRect clip;
				BPicture pic;
				if (spoolFile->Read(&where, sizeof(where)) != sizeof(where)
					|| spoolFile->Read(&clip, sizeof(clip)) != sizeof(clip)
					|| pic.Unflatten(spoolFile) != B_OK
					|| spoolFile->Position() > page.nextPageOffset) {
					ok = false;
					break;
				}
				if (clip.IsValid() && clip.Width() > 0.0f && clip.Height() > 0.0f) {
					BRegion region(clip);
					view->ConstrainClippingRegion(&region);
				} else {
					view->ConstrainClippingRegion(nullptr);
				}
				view->DrawPicture(&pic, where);
			}
			view->ConstrainClippingRegion(nullptr);
			view->Sync();
			bitmap.Unlock();
		} else {
			ok = false;
			break;
		}
		if (!ok)
			break;

		const size_t stride = static_cast<size_t>(bitmap.BytesPerRow());
		const size_t totalBytes = static_cast<size_t>(bitmap.BitsLength());
		bool converted = color
			? ConvertBgraToRgb24(static_cast<const uint8_t*>(bitmap.Bits()),
				stride, totalBytes, widthPx, heightPx, rasterBuf)
			: ConvertBgraToGray8(static_cast<const uint8_t*>(bitmap.Bits()),
				stride, totalBytes, widthPx, heightPx, rasterBuf);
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
		&& reply.find("\"status\":\"job_submitted\"") != std::string::npos) {
		LogAddon("INFO", "take_job submitted successfully (%u page(s))", pageCount);
		result->what = 'okok';
	} else {
		LogAddon("ERROR", "take_job failed: ok=%d reply=%s", ok ? 1 : 0, reply.c_str());
	}

	close(fd);
	return result;
}

extern "C" _EXPORT BMessage*
take_job(BFile* spoolFile, BNode* spoolDir, BMessage*)
{
	try {
		return TakeJobImpl(spoolFile, spoolDir);
	} catch (...) {
		return new BMessage('baad');
	}
}
