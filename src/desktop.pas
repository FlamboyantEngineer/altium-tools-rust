function FindProject(FileName : String) : IProject;
var
    WS : IWorkspace;
    I : Integer;
begin
    Result := Nil;
    WS := GetWorkspace;
    for I := 0 to WS.DM_ProjectCount - 1 do
        if SameText(WS.DM_Projects(I).DM_ProjectFullPath, FileName) then
        begin
            Result := WS.DM_Projects(I);
            Exit;
        end;
end;

function Loaded(FileName, Kind : String) : Boolean;
begin
    if Kind = 'Project' then
        Result := FindProject(FileName) <> Nil
    else
        Result := Client.GetDocumentByPath(FileName) <> Nil;
end;

procedure NamedObject(Command, Kind, FileName : String);
begin
    ResetParameters;
    AddStringParameter('ObjectKind', Kind);
    AddStringParameter('FileName', FileName);
    if Command = 'SaveObject' then AddStringParameter('SaveMode', 'Standard');
    RunProcess('WorkspaceManager:' + Command);
end;

function SaveEditor(FileName : String) : Boolean;
var Doc : IServerDocument;
begin
    Result := True;
    Doc := Client.GetDocumentByPath(FileName);
    if Doc = Nil then Exit;
    if Doc.Modified then
    begin
        NamedObject('SaveObject', 'Document', FileName);
        Doc := Client.GetDocumentByPath(FileName);
        Result := False;
        if Doc <> Nil then Result := not Doc.Modified;
    end;
end;

function SaveDesign(FileName, Kind : String) : Boolean;
var
    Project : IProject;
    I : Integer;
begin
    if Kind = 'Document' then
    begin
        Result := SaveEditor(FileName);
        Exit;
    end;
    Result := False;
    Project := FindProject(FileName);
    if Project = Nil then Exit;
    for I := 0 to Project.DM_LogicalDocumentCount - 1 do
        if not SaveEditor(Project.DM_LogicalDocuments(I).DM_FullPath) then Exit;
    NamedObject('SaveObject', 'Project', FileName);
    Result := True;
end;

function ExecuteDesign(FileName, Kind, Mode : String) : String;
begin
    Result := 'ok';
    if (Mode <> 'open') and Loaded(FileName, Kind) then
    begin
        if not SaveDesign(FileName, Kind) then
        begin
            Result := 'An editor still has unsaved changes. The design was left open.';
            Exit;
        end;
        if Mode = 'save' then Exit;
        NamedObject('CloseObject', Kind, FileName);
        if Loaded(FileName, Kind) then
        begin
            Result := 'Altium Designer did not close the selected design.';
            Exit;
        end;
    end;
    if Mode = 'close' then Exit;
    if Mode = 'save' then
    begin
        Result := 'The design is not open in this instance.';
        Exit;
    end;
    if not Loaded(FileName, Kind) then NamedObject('OpenObject', Kind, FileName);
    if not Loaded(FileName, Kind) then Result := 'Altium Designer did not open the selected design.';
end;

procedure Manage(FileName, Kind, Mode, Reply : String);
var Lines : TStringList;
begin
    Lines := TStringList.Create;
    try
        try
            Lines.Add(ExecuteDesign(FileName, Kind, Mode));
        except
            Lines.Add('Altium Designer rejected the requested operation.');
        end;
        Lines.SaveToFile(Reply);
    finally
        Lines.Free;
    end;
end;
