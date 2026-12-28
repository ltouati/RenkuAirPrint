// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

// Thin RenkuOS/Haiku Print Driver Add-on ("add-ons/Print/AirPrint").
// Bridges PrintAddOnServer (BPrintJob / BPicture spool files) to renku-airprintd
// over a local Unix domain socket, with native Haiku Page Setup and Job Setup dialogs.

#include "AirPrintBridgeCore.h"

#include <Alert.h>
#include <Bitmap.h>
#include <Button.h>
#include <Directory.h>
#include <File.h>
#include <LayoutBuilder.h>
#include <MenuField.h>
#include <MenuItem.h>
#include <Message.h>
#include <Node.h>
#include <OS.h>
#include <Picture.h>
#include <PopUpMenu.h>
#include <PrintJob.h>
#include <RadioButton.h>
#include <Rect.h>
#include <Region.h>
#include <Screen.h>
#include <SeparatorView.h>
#include <String.h>
#include <TextControl.h>
#include <View.h>
#include <Window.h>

#include <cerrno>
#include <cmath>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <exception>
#include <fcntl.h>
#include <limits>
#include <new>
#include <pwd.h>
#include <string>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/un.h>
#include <sys/wait.h>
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

struct PaperPreset {
	const char* label;
	const char* ippMedia;
	float widthPt;
	float heightPt;
};

// Exact point sizes matching Haiku print_server ConfigWindow::GetPageFormat()
static const PaperPreset kPaperPresets[] = {
	{"A4", "iso_a4_210x297mm", 595.0f, 842.0f},
	{"Letter", "na_letter_8.5x11in", 612.0f, 792.0f},
	{"Legal", "na_legal_8.5x14in", 612.0f, 1008.0f},
	{"A5", "iso_a5_148x210mm", 421.0f, 595.0f},
	{"A3", "iso_a3_297x420mm", 842.0f, 1190.0f},
	{"B5", "iso_b5_176x250mm", 501.0f, 709.0f},
	{"4x6 Photo", "na_index-4x6_4x6in", 288.0f, 432.0f},
};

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

	(void)AppendSafeLogLine(DefaultLogPath(), level, "addon", msg);
}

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

static void
TrySpawnDaemon(const char* binPath)
{
	if (access(binPath, X_OK) != 0)
		return;
	LogAddon("INFO", "auto-starting %s", binPath);

	// Double-fork so the intermediate child exits immediately and is reaped
	// by waitpid(), preventing zombie processes inside print_addon_server.
	pid_t first = fork();
	if (first < 0)
		return;
	if (first > 0) {
		while (waitpid(first, nullptr, 0) < 0 && errno == EINTR) {
		}
		return;
	}

	setsid();
	pid_t second = fork();
	if (second != 0)
		_exit(second < 0 ? 127 : 0);

	int devnull = open("/dev/null", O_RDWR);
	if (devnull >= 0) {
		dup2(devnull, STDIN_FILENO);
		dup2(devnull, STDOUT_FILENO);
		dup2(devnull, STDERR_FILENO);
		if (devnull > STDERR_FILENO)
			close(devnull);
	}
	long maxFd = sysconf(_SC_OPEN_MAX);
	if (maxFd < 64)
		maxFd = 256;
	else if (maxFd > 1024)
		maxFd = 1024;
	for (int fd = STDERR_FILENO + 1; fd < static_cast<int>(maxFd); ++fd)
		close(fd);

	char* const argv[] = {const_cast<char*>(binPath), nullptr};
	execv(binPath, argv);
	_exit(127);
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

static void
ReplaceRect(BMessage* msg, const char* name, const BRect& rect)
{
	msg->RemoveName(name);
	msg->AddRect(name, rect);
}

static void
ReplaceInt32(BMessage* msg, const char* name, int32 val)
{
	msg->RemoveName(name);
	msg->AddInt32(name, val);
}

static void
ReplaceFloat(BMessage* msg, const char* name, float val)
{
	msg->RemoveName(name);
	msg->AddFloat(name, val);
}

static void
ReplaceBool(BMessage* msg, const char* name, bool val)
{
	msg->RemoveName(name);
	msg->AddBool(name, val);
}

static void
ReplaceString(BMessage* msg, const char* name, const char* val)
{
	msg->RemoveName(name);
	msg->AddString(name, val);
}

static const PaperPreset&
PresetForMedia(const BString& media)
{
	for (const auto& preset : kPaperPresets) {
		if (media.ICompare(preset.ippMedia) == 0 || media.ICompare(preset.label) == 0)
			return preset;
	}
	return kPaperPresets[0]; // A4 default
}

static size_t
DetectSelectedPaperIndex(const BMessage* settings, const BString& defaultMedia)
{
	BString media;
	if (settings->FindString(kAttrAirPrintMedia, &media) == B_OK && !media.IsEmpty()) {
		for (size_t i = 0; i < sizeof(kPaperPresets) / sizeof(kPaperPresets[0]); ++i) {
			if (media.ICompare(kPaperPresets[i].ippMedia) == 0)
				return i;
		}
	}
	BRect rect;
	if (settings->FindRect("paper_rect", &rect) == B_OK) {
		float w = std::floor(rect.Width() + 0.5f);
		float h = std::floor(rect.Height() + 0.5f);
		for (size_t i = 0; i < sizeof(kPaperPresets) / sizeof(kPaperPresets[0]); ++i) {
			if ((kPaperPresets[i].widthPt == w && kPaperPresets[i].heightPt == h)
				|| (kPaperPresets[i].widthPt == h && kPaperPresets[i].heightPt == w)) {
				return i;
			}
		}
	}
	for (size_t i = 0; i < sizeof(kPaperPresets) / sizeof(kPaperPresets[0]); ++i) {
		if (defaultMedia.ICompare(kPaperPresets[i].ippMedia) == 0)
			return i;
	}
	return 0;
}

static void
AllowOnlyDigits(BTextControl* control)
{
	if (control == nullptr || control->TextView() == nullptr)
		return;
	BTextView* tv = control->TextView();
	for (uint32 ch = 0; ch < 128; ++ch) {
		if (ch < '0' || ch > '9')
			tv->DisallowChar(ch);
	}
}

class AirPrintPageSetupWindow : public BWindow {
public:
	AirPrintPageSetupWindow(const BString& printerName, BMessage* settings,
		const BString& defaultMedia, int32 defaultDpi)
		:
		BWindow(BRect(0, 0, 340, 200), "Page Setup",
			B_TITLED_WINDOW_LOOK, B_MODAL_APP_WINDOW_FEEL,
			B_NOT_RESIZABLE | B_NOT_MINIMIZABLE | B_NOT_ZOOMABLE
				| B_AUTO_UPDATE_SIZE_LIMITS | B_CLOSE_ON_ESCAPE),
		fSettings(settings),
		fDoneSem(create_sem(0, "airprint_page_setup")),
		fResult(B_CANCEL),
		fCompleted(false)
	{
		if (!printerName.IsEmpty()) {
			BString title(printerName);
			title << " — Page Setup";
			SetTitle(title.String());
		}

		size_t selectedPaper = DetectSelectedPaperIndex(settings, defaultMedia);
		BPopUpMenu* paperMenu = new BPopUpMenu("Paper");
		paperMenu->SetRadioMode(true);
		for (size_t i = 0; i < sizeof(kPaperPresets) / sizeof(kPaperPresets[0]); ++i) {
			BMessage* m = new BMessage(kMsgPaperChanged);
			m->AddInt32("index", static_cast<int32>(i));
			BMenuItem* item = new BMenuItem(kPaperPresets[i].label, m);
			paperMenu->AddItem(item);
			if (i == selectedPaper)
				item->SetMarked(true);
		}
		fPaperField = new BMenuField("paper_size", "Paper size:", paperMenu);

		int32 orientation = 0;
		settings->FindInt32("orientation", &orientation);
		BPopUpMenu* orientMenu = new BPopUpMenu("Orientation");
		orientMenu->SetRadioMode(true);
		BMenuItem* portraitItem = new BMenuItem("Portrait", new BMessage(kMsgOrientChanged));
		BMenuItem* landscapeItem = new BMenuItem("Landscape", new BMessage(kMsgOrientChanged));
		orientMenu->AddItem(portraitItem);
		orientMenu->AddItem(landscapeItem);
		if (orientation == 1)
			landscapeItem->SetMarked(true);
		else
			portraitItem->SetMarked(true);
		fOrientField = new BMenuField("orientation", "Orientation:", orientMenu);

		int32 dpi = defaultDpi;
		if (settings->FindInt32("xres", &dpi) != B_OK) {
			int64 x64 = 0;
			if (settings->FindInt64("xres", &x64) == B_OK)
				dpi = static_cast<int32>(x64);
		}
		if (dpi != 600)
			dpi = 300;
		BPopUpMenu* dpiMenu = new BPopUpMenu("Resolution");
		dpiMenu->SetRadioMode(true);
		BMenuItem* dpi300 = new BMenuItem("300 DPI (Standard)", nullptr);
		BMenuItem* dpi600 = new BMenuItem("600 DPI (High)", nullptr);
		dpiMenu->AddItem(dpi300);
		dpiMenu->AddItem(dpi600);
		if (dpi == 600)
			dpi600->SetMarked(true);
		else
			dpi300->SetMarked(true);
		fDpiField = new BMenuField("resolution", "Resolution:", dpiMenu);

		float scaleVal = 100.0f;
		settings->FindFloat("scale", &scaleVal);
		if (scaleVal <= 0.0f || scaleVal > 400.0f)
			scaleVal = 100.0f;
		BString scaleStr;
		scaleStr << static_cast<int32>(std::round(scaleVal));
		fScaleControl = new BTextControl("scale", "Scale (%):", scaleStr.String(), nullptr);
		AllowOnlyDigits(fScaleControl);

		BButton* cancelBtn = new BButton("cancel", "Cancel", new BMessage(kMsgCancel));
		BButton* okBtn = new BButton("ok", "OK", new BMessage(kMsgOk));
		okBtn->MakeDefault(true);

		BLayoutBuilder::Group<>(this, B_VERTICAL, B_USE_DEFAULT_SPACING)
			.SetInsets(B_USE_WINDOW_SPACING)
			.AddGrid(B_USE_DEFAULT_SPACING, B_USE_HALF_ITEM_SPACING)
				.Add(fPaperField->CreateLabelLayoutItem(), 0, 0)
				.Add(fPaperField->CreateMenuBarLayoutItem(), 1, 0)
				.Add(fOrientField->CreateLabelLayoutItem(), 0, 1)
				.Add(fOrientField->CreateMenuBarLayoutItem(), 1, 1)
				.Add(fDpiField->CreateLabelLayoutItem(), 0, 2)
				.Add(fDpiField->CreateMenuBarLayoutItem(), 1, 2)
				.Add(fScaleControl->CreateLabelLayoutItem(), 0, 3)
				.Add(fScaleControl->CreateTextViewLayoutItem(), 1, 3)
			.End()
			.Add(new BSeparatorView(B_HORIZONTAL))
			.AddGroup(B_HORIZONTAL, B_USE_DEFAULT_SPACING)
				.AddGlue()
				.Add(cancelBtn)
				.Add(okBtn)
			.End();

		CenterOnScreen();
	}

	~AirPrintPageSetupWindow() override
	{
		if (fDoneSem >= 0)
			delete_sem(fDoneSem);
	}

	status_t Go()
	{
		if (fDoneSem < 0) {
			if (Lock())
				Quit();
			return B_NO_MEMORY;
		}
		Show();
		while (acquire_sem(fDoneSem) == B_INTERRUPTED) {
		}
		status_t res = fResult;
		if (Lock())
			Quit();
		return res;
	}

	bool QuitRequested() override
	{
		Complete(B_CANCEL);
		return false;
	}

	void MessageReceived(BMessage* msg) override
	{
		switch (msg->what) {
			case kMsgOk:
				ApplyToMessage();
				Complete(B_OK);
				break;
			case kMsgCancel:
				Complete(B_CANCEL);
				break;
			default:
				BWindow::MessageReceived(msg);
				break;
		}
	}

private:
	enum {
		kMsgOk = 'apok',
		kMsgCancel = 'apcn',
		kMsgPaperChanged = 'appp',
		kMsgOrientChanged = 'apor',
	};

	void Complete(status_t result)
	{
		if (fCompleted)
			return;
		fCompleted = true;
		fResult = result;
		if (fDoneSem >= 0)
			release_sem(fDoneSem);
	}

	void ApplyToMessage()
	{
		int32 paperIdx = 0;
		if (BMenuItem* marked = fPaperField->Menu()->FindMarked())
			paperIdx = fPaperField->Menu()->IndexOf(marked);
		if (paperIdx < 0
			|| paperIdx >= static_cast<int32>(sizeof(kPaperPresets) / sizeof(kPaperPresets[0]))) {
			paperIdx = 0;
		}
		const PaperPreset& preset = kPaperPresets[paperIdx];

		int32 orientation = 0;
		if (BMenuItem* marked = fOrientField->Menu()->FindMarked())
			orientation = fOrientField->Menu()->IndexOf(marked) == 1 ? 1 : 0;

		int32 dpi = 300;
		if (BMenuItem* marked = fDpiField->Menu()->FindMarked())
			dpi = fDpiField->Menu()->IndexOf(marked) == 1 ? 600 : 300;

		float scale = static_cast<float>(
			ParseClampedInt32(fScaleControl->Text(), 10, 400, 100));

		float w = (orientation == 1) ? preset.heightPt : preset.widthPt;
		float h = (orientation == 1) ? preset.widthPt : preset.heightPt;
		BRect paperRect(0.0f, 0.0f, w, h);
		BRect printableRect(12.0f, 12.0f, w - 12.0f, h - 12.0f);

		ReplaceRect(fSettings, "paper_rect", paperRect);
		ReplaceRect(fSettings, "printable_rect", printableRect);
		ReplaceInt32(fSettings, "orientation", orientation);
		ReplaceInt32(fSettings, "xres", dpi);
		ReplaceInt32(fSettings, "yres", dpi);
		ReplaceFloat(fSettings, "scale", scale);
		ReplaceString(fSettings, kAttrAirPrintMedia, preset.ippMedia);
		fSettings->what = 'okok';
	}

	BMessage* fSettings;
	sem_id fDoneSem;
	status_t fResult;
	bool fCompleted;
	BMenuField* fPaperField;
	BMenuField* fOrientField;
	BMenuField* fDpiField;
	BTextControl* fScaleControl;
};

class AirPrintJobSetupWindow : public BWindow {
public:
	AirPrintJobSetupWindow(const BString& printerName, BMessage* settings,
		bool defaultColor, const BString& defaultDuplex)
		:
		BWindow(BRect(0, 0, 340, 230), "Print Setup",
			B_TITLED_WINDOW_LOOK, B_MODAL_APP_WINDOW_FEEL,
			B_NOT_RESIZABLE | B_NOT_MINIMIZABLE | B_NOT_ZOOMABLE
				| B_AUTO_UPDATE_SIZE_LIMITS | B_CLOSE_ON_ESCAPE),
		fSettings(settings),
		fDoneSem(create_sem(0, "airprint_job_setup")),
		fResult(B_CANCEL),
		fCompleted(false)
	{
		if (!printerName.IsEmpty()) {
			BString title(printerName);
			title << " — Job Setup";
			SetTitle(title.String());
		}

		int32 firstPage = 1;
		int32 lastPage = std::numeric_limits<int32>::max();
		settings->FindInt32("first_page", &firstPage);
		settings->FindInt32("last_page", &lastPage);
		bool allPages = (firstPage <= 1 && lastPage == std::numeric_limits<int32>::max());

		fAllRadio = new BRadioButton("all_pages", "All pages", new BMessage(kMsgRangeToggle));
		fRangeRadio = new BRadioButton("range_pages", "Page range:", new BMessage(kMsgRangeToggle));
		fAllRadio->SetValue(allPages ? B_CONTROL_ON : B_CONTROL_OFF);
		fRangeRadio->SetValue(allPages ? B_CONTROL_OFF : B_CONTROL_ON);

		BString fromStr, toStr;
		fromStr << (firstPage > 0 ? firstPage : 1);
		toStr << (lastPage < 100000 && lastPage >= firstPage ? lastPage : 1);
		fFromControl = new BTextControl("from", "From:", fromStr.String(), nullptr);
		fToControl = new BTextControl("to", "To:", toStr.String(), nullptr);
		AllowOnlyDigits(fFromControl);
		AllowOnlyDigits(fToControl);
		fFromControl->SetEnabled(!allPages);
		fToControl->SetEnabled(!allPages);

		int32 copies = 1;
		settings->FindInt32("copies", &copies);
		if (copies < 1 || copies > 999)
			copies = 1;
		BString copiesStr;
		copiesStr << copies;
		fCopiesControl = new BTextControl("copies", "Copies:", copiesStr.String(), nullptr);
		AllowOnlyDigits(fCopiesControl);

		bool color = defaultColor;
		settings->FindBool(kAttrAirPrintColor, &color);
		BPopUpMenu* colorMenu = new BPopUpMenu("Color");
		colorMenu->SetRadioMode(true);
		BMenuItem* colorItem = new BMenuItem("Color", nullptr);
		BMenuItem* monoItem = new BMenuItem("Black & White", nullptr);
		colorMenu->AddItem(colorItem);
		colorMenu->AddItem(monoItem);
		if (color)
			colorItem->SetMarked(true);
		else
			monoItem->SetMarked(true);
		fColorField = new BMenuField("color_mode", "Color:", colorMenu);

		BString duplex(defaultDuplex);
		settings->FindString(kAttrAirPrintDuplex, &duplex);
		BPopUpMenu* duplexMenu = new BPopUpMenu("Duplex");
		duplexMenu->SetRadioMode(true);
		BMenuItem* dOff = new BMenuItem("One-sided", nullptr);
		BMenuItem* dLong = new BMenuItem("Two-sided (Long edge)", nullptr);
		BMenuItem* dShort = new BMenuItem("Two-sided (Short edge)", nullptr);
		duplexMenu->AddItem(dOff);
		duplexMenu->AddItem(dLong);
		duplexMenu->AddItem(dShort);
		if (duplex == "two_sided_long_edge")
			dLong->SetMarked(true);
		else if (duplex == "two_sided_short_edge")
			dShort->SetMarked(true);
		else
			dOff->SetMarked(true);
		fDuplexField = new BMenuField("duplex_mode", "Two-sided:", duplexMenu);

		BButton* cancelBtn = new BButton("cancel", "Cancel", new BMessage(kMsgCancel));
		BButton* okBtn = new BButton("ok", "OK", new BMessage(kMsgOk));
		okBtn->MakeDefault(true);

		BLayoutBuilder::Group<>(this, B_VERTICAL, B_USE_DEFAULT_SPACING)
			.SetInsets(B_USE_WINDOW_SPACING)
			.Add(fAllRadio)
			.Add(fRangeRadio)
			.AddGrid(B_USE_DEFAULT_SPACING, B_USE_HALF_ITEM_SPACING)
				.Add(fFromControl->CreateLabelLayoutItem(), 0, 0)
				.Add(fFromControl->CreateTextViewLayoutItem(), 1, 0)
				.Add(fToControl->CreateLabelLayoutItem(), 0, 1)
				.Add(fToControl->CreateTextViewLayoutItem(), 1, 1)
				.Add(fCopiesControl->CreateLabelLayoutItem(), 0, 2)
				.Add(fCopiesControl->CreateTextViewLayoutItem(), 1, 2)
				.Add(fColorField->CreateLabelLayoutItem(), 0, 3)
				.Add(fColorField->CreateMenuBarLayoutItem(), 1, 3)
				.Add(fDuplexField->CreateLabelLayoutItem(), 0, 4)
				.Add(fDuplexField->CreateMenuBarLayoutItem(), 1, 4)
			.End()
			.Add(new BSeparatorView(B_HORIZONTAL))
			.AddGroup(B_HORIZONTAL, B_USE_DEFAULT_SPACING)
				.AddGlue()
				.Add(cancelBtn)
				.Add(okBtn)
			.End();

		CenterOnScreen();
	}

	~AirPrintJobSetupWindow() override
	{
		if (fDoneSem >= 0)
			delete_sem(fDoneSem);
	}

	status_t Go()
	{
		if (fDoneSem < 0) {
			if (Lock())
				Quit();
			return B_NO_MEMORY;
		}
		Show();
		while (acquire_sem(fDoneSem) == B_INTERRUPTED) {
		}
		status_t res = fResult;
		if (Lock())
			Quit();
		return res;
	}

	bool QuitRequested() override
	{
		Complete(B_CANCEL);
		return false;
	}

	void MessageReceived(BMessage* msg) override
	{
		switch (msg->what) {
			case kMsgRangeToggle: {
				bool useRange = (fRangeRadio->Value() == B_CONTROL_ON);
				fFromControl->SetEnabled(useRange);
				fToControl->SetEnabled(useRange);
				break;
			}
			case kMsgOk:
				ApplyToMessage();
				Complete(B_OK);
				break;
			case kMsgCancel:
				Complete(B_CANCEL);
				break;
			default:
				BWindow::MessageReceived(msg);
				break;
		}
	}

private:
	enum {
		kMsgOk = 'ajok',
		kMsgCancel = 'ajcn',
		kMsgRangeToggle = 'ajrg',
	};

	void Complete(status_t result)
	{
		if (fCompleted)
			return;
		fCompleted = true;
		fResult = result;
		if (fDoneSem >= 0)
			release_sem(fDoneSem);
	}

	void ApplyToMessage()
	{
		int32 firstPage = 1;
		int32 lastPage = std::numeric_limits<int32>::max();
		if (fRangeRadio->Value() == B_CONTROL_ON) {
			firstPage = ParseClampedInt32(fFromControl->Text(), 1, 100000, 1);
			lastPage = ParseClampedInt32(fToControl->Text(), firstPage, 100000, firstPage);
		}

		int32 copies = ParseClampedInt32(fCopiesControl->Text(), 1, 999, 1);

		bool color = true;
		if (BMenuItem* marked = fColorField->Menu()->FindMarked())
			color = (fColorField->Menu()->IndexOf(marked) == 0);

		const char* duplex = "one_sided";
		if (BMenuItem* marked = fDuplexField->Menu()->FindMarked()) {
			int32 idx = fDuplexField->Menu()->IndexOf(marked);
			if (idx == 1)
				duplex = "two_sided_long_edge";
			else if (idx == 2)
				duplex = "two_sided_short_edge";
		}

		ReplaceInt32(fSettings, "first_page", firstPage);
		ReplaceInt32(fSettings, "last_page", lastPage);
		ReplaceInt32(fSettings, "copies", copies);
		ReplaceBool(fSettings, kAttrAirPrintColor, color);
		ReplaceString(fSettings, kAttrAirPrintDuplex, duplex);
		fSettings->what = 'okok';
	}

	BMessage* fSettings;
	sem_id fDoneSem;
	status_t fResult;
	bool fCompleted;
	BRadioButton* fAllRadio;
	BRadioButton* fRangeRadio;
	BTextControl* fFromControl;
	BTextControl* fToControl;
	BTextControl* fCopiesControl;
	BMenuField* fColorField;
	BMenuField* fDuplexField;
};

extern "C" _EXPORT char*
add_printer(char* printerName)
{
	return printerName;
}

extern "C" _EXPORT BMessage*
default_settings(BNode* spoolDir)
{
	int32 dpi = 300;
	BString media("iso_a4_210x297mm");
	if (spoolDir != nullptr) {
		int32 attrDpi = 300;
		if (spoolDir->ReadAttr(kAttrAirPrintDpi, B_INT32_TYPE, 0, &attrDpi, sizeof(attrDpi))
				== static_cast<ssize_t>(sizeof(attrDpi))) {
			dpi = attrDpi;
		}
		spoolDir->ReadAttrString(kAttrAirPrintMedia, &media);
	}
	if (dpi < 72 || dpi > 2400)
		dpi = 300;

	const PaperPreset& preset = PresetForMedia(media);
	BMessage* settings = new BMessage('okok');
	settings->AddInt32("xres", dpi);
	settings->AddInt32("yres", dpi);
	settings->AddRect("paper_rect", BRect(0.0f, 0.0f, preset.widthPt, preset.heightPt));
	settings->AddRect("printable_rect",
		BRect(12.0f, 12.0f, preset.widthPt - 12.0f, preset.heightPt - 12.0f));
	settings->AddInt32("orientation", 0);
	settings->AddInt32("copies", 1);
	settings->AddFloat("scale", 100.0f);
	settings->AddString(kAttrAirPrintMedia, preset.ippMedia);
	return settings;
}

extern "C" _EXPORT BMessage*
config_page(BNode* spoolDir, BMessage* msg)
{
	try {
		BString printerName, defaultMedia("iso_a4_210x297mm");
		int32 defaultDpi = 300;
		if (spoolDir != nullptr) {
			spoolDir->ReadAttrString("Printer Name", &printerName);
			spoolDir->ReadAttrString(kAttrAirPrintMedia, &defaultMedia);
			int32 attrDpi = 300;
			if (spoolDir->ReadAttr(kAttrAirPrintDpi, B_INT32_TYPE, 0, &attrDpi, sizeof(attrDpi))
					== static_cast<ssize_t>(sizeof(attrDpi))) {
				defaultDpi = attrDpi;
			}
		}
		LogAddon("INFO", "config_page opened for '%s'", printerName.String());

		BMessage* copy = (msg != nullptr) ? new BMessage(*msg) : default_settings(spoolDir);
		if (copy == nullptr)
			return nullptr;
		AirPrintPageSetupWindow* win = new AirPrintPageSetupWindow(
			printerName, copy, defaultMedia, defaultDpi);
		if (win->Go() != B_OK) {
			delete copy;
			return nullptr;
		}
		return copy;
	} catch (...) {
		return nullptr;
	}
}

extern "C" _EXPORT BMessage*
config_job(BNode* spoolDir, BMessage* msg)
{
	try {
		BString printerName, defaultDuplex("one_sided");
		bool defaultColor = true;
		if (spoolDir != nullptr) {
			spoolDir->ReadAttrString("Printer Name", &printerName);
			spoolDir->ReadAttrString(kAttrAirPrintDuplex, &defaultDuplex);
			bool attrColor = true;
			if (spoolDir->ReadAttr(kAttrAirPrintColor, B_BOOL_TYPE, 0, &attrColor,
					sizeof(attrColor)) == static_cast<ssize_t>(sizeof(attrColor))) {
				defaultColor = attrColor;
			}
		}
		LogAddon("INFO", "config_job opened for '%s'", printerName.String());

		BMessage* copy = (msg != nullptr) ? new BMessage(*msg) : default_settings(spoolDir);
		if (copy == nullptr)
			return nullptr;
		if (!copy->HasRect("paper_rect")) {
			BMessage* def = default_settings(spoolDir);
			if (def != nullptr) {
				BRect r;
				if (def->FindRect("paper_rect", &r) == B_OK)
					copy->AddRect("paper_rect", r);
				if (def->FindRect("printable_rect", &r) == B_OK)
					copy->AddRect("printable_rect", r);
				delete def;
			}
		}
		AirPrintJobSetupWindow* win = new AirPrintJobSetupWindow(
			printerName, copy, defaultColor, defaultDuplex);
		if (win->Go() != B_OK) {
			delete copy;
			return nullptr;
		}
		return copy;
	} catch (...) {
		return nullptr;
	}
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

	// Honor per-job user selections from Page Setup / Job Setup dialogs
	bool jobColor = color;
	if (jobSettings.FindBool(kAttrAirPrintColor, &jobColor) == B_OK)
		color = jobColor;
	BString jobDuplex;
	if (jobSettings.FindString(kAttrAirPrintDuplex, &jobDuplex) == B_OK && !jobDuplex.IsEmpty())
		duplex = jobDuplex.String();
	BString jobMedia;
	if (jobSettings.FindString(kAttrAirPrintMedia, &jobMedia) == B_OK && !jobMedia.IsEmpty())
		mediaName = jobMedia.String();

	LogAddon("INFO", "take_job start: target=%s:%u tls=%d pages=%zu media=%s color=%d",
		target.ip.c_str(), static_cast<unsigned>(target.port), target.useTls ? 1 : 0,
		pages.size(), mediaName.c_str(), color ? 1 : 0);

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
		LogAddon("ERROR", "daemon rejected submit_raster_job: %s", reply.c_str());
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
	float userScale = 100.0f;
	jobSettings.FindFloat("scale", &userScale);
	if (!std::isfinite(userScale) || userScale < 10.0f || userScale > 400.0f)
		userScale = 100.0f;
	const float scale = (static_cast<float>(dpi) / 72.0f) * (userScale / 100.0f);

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
		return new (std::nothrow) BMessage('baad');
	}
}
