declare extern type LeafturnPageInfo with
    read Index: number
    read Path: string
    read RawPath: string
    read Size: number
    read IsBook: boolean
end

declare extern type LeafturnPage extends LeafturnPageInfo with
    read Width: nil
    read Height: nil
end

declare extern type LeafturnViewPage extends LeafturnPageInfo with
    read Width: number
    read Height: number
end

declare extern type LeafturnPageList with
    [number]: LeafturnPage?
    function __len(self): number
    function __iter(self): ((nil, number) -> (number?, LeafturnPage), nil, number)
end

declare extern type LeafturnViewPageList with
    [number]: LeafturnViewPage?
    function __len(self): number
    function __iter(self): ((nil, number) -> (number?, LeafturnViewPage), nil, number)
end

declare extern type LeafturnBook with
    read Path: string?
    read IsMedia: boolean
    read IsNew: boolean
    read IsBookmarked: boolean
    read Pages: LeafturnPageList
    read ViewPages: LeafturnViewPageList
end
